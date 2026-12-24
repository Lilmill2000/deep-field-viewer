//! `dfv_app info <in> [--json]` (PHASE2_DESIGN §7.2): what the picture is,
//! from `Store::open` alone (headers; nothing is decoded).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use dfv_engine::colour::profile_name;
use dfv_engine::how::Count;
use dfv_engine::tiff::pages::{sizes, Alike};
use dfv_engine::{Budget, Doing, Header, Kind, Store};

use crate::args::Info;
use crate::cmd_decode::{cancel_asked, failure, name_of, put_error};
use crate::trace::{ms, Trace};
use crate::{json, words, EXIT_CANCELLED, EXIT_DONE};

/// `{n:,}`: digits in threes, with commas.
pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Python's `f"{x:g}"`: 6 significant digits, trailing zeros dropped, an
/// exponent (at least two digits) below 1e-4 and from 1e6.
pub fn py_g(x: f64) -> String {
    if !x.is_finite() {
        return if x.is_nan() { "nan".into() } else if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    // Rounded to 6 significant digits first; the exponent is the rounded one's.
    let sci = format!("{x:.5e}");
    let (mant, exp) = sci.split_once('e').expect("an exponent");
    let exp: i32 = exp.parse().expect("a number");
    let strip = |s: &str| -> String {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s.to_string()
        }
    };
    if (-4..6).contains(&exp) {
        strip(&format!("{:.*}", (5 - exp) as usize, x))
    } else {
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{}e{sign}{:02}", strip(mant), exp.abs())
    }
}

/// The kind as messages name it (`formats._NAMES`), else the engine's name.
fn kind_name(h: &Header) -> &'static str {
    h.kind.display_name().unwrap_or(h.kind.as_str())
}

/// How many pages a file has, and the sizes of them where there are several.
fn pages(store: &Store) -> (Count, Vec<Alike>) {
    /// (100,000 pages that the PC has not read lately take ten times as long.)
    const LOOK: Duration = Duration::from_secs(2);
    let (h, open) = (store.header(), store.pages());
    if h.kind != Kind::Tiff || !(open.more || open.pages > 1) {
        return (open, Vec::new());
    }
    // (Opened a moment ago: what can't be read now has gone since.)
    let (sizes, count) = sizes(&h.file, LOOK).unwrap_or((Vec::new(), open));
    (count, if count.pages > 1 { sizes } else { Vec::new() })
}

/// Runs of pages of one size: the first and the last of each, from 1.
fn runs(pages: &[Alike]) -> impl Iterator<Item = (u32, u32, &Alike)> {
    let mut last = 0;
    pages.iter().map(move |alike| {
        let first = last + 1;
        last += alike.pages;
        (first, last, alike)
    })
}

/// How many pages there are, and how large they are, in a line.
fn pages_line(count: Count, pages: &[Alike]) -> String {
    /// Runs told one by one.
    const TOLD: usize = 20;
    let size = |a: &Alike| format!("{} x {} px", grouped(a.width), grouped(a.height));
    let mut out = format!("pages: {}{}", grouped(count.pages as u64), if count.more { " or more" } else { "" });
    if let [all] = pages {
        return format!("{out}, each {}", size(all));
    }
    for (n, (first, last, alike)) in runs(pages).take(TOLD).enumerate() {
        out += if n == 0 { ": " } else { "; " };
        out += &if first == last { format!("{first}, ") } else { format!("{first} to {last}, each ") };
        out += &size(alike);
    }
    if pages.len() > TOLD {
        out += "; and others";
    }
    out
}

/// The plain lines of §7.2, and one about the pages where there are several.
fn plain(h: &Header, (count, pages): (Count, &[Alike]), profile: &Result<Option<String>, dfv_engine::Error>) -> String {
    let name = h.path.file_name().map_or_else(|| h.path.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned());
    let resolution = match h.ppi.filter(|p| p.is_finite()) {
        Some(p) => format!("resolution: {} ppi", py_g(p)),
        None => "resolution: not recorded".into(),
    };
    let colour = match profile {
        Ok(Some(n)) => format!("colour profile: {n}"),
        Ok(None) => "colour profile: none".into(),
        Err(_) => format!(
            "colour profile: {} bytes (this tool can't name it yet)",
            grouped(h.icc.as_ref().map_or(0, |i| i.len() as u64))
        ),
    };
    let turn = if h.turn == 1 { "orientation: as stored".to_string() } else { format!("orientation: EXIF {}", h.turn) };
    let mut lines = vec![
        name,
        format!(
            "{}, {} x {} px, {}-bit {}",
            kind_name(h),
            grouped(h.width as u64),
            grouped(h.height as u64),
            h.bits,
            if h.grey { "grey" } else { "colour" }
        ),
        resolution,
        colour,
        turn,
        format!("read by: {}", h.how),
    ];
    if count.pages > 1 {
        lines.insert(2, pages_line(count, pages));
    }
    lines.join("\n")
}

/// The `--json` object of §7.2.
fn json_line(h: &Header, (count, pages): (Count, &[Alike]), profile: &Result<Option<String>, dfv_engine::Error>) -> String {
    let mut o = json::Obj::new();
    o.put("path", json::str(&h.path.to_string_lossy()))
        .put("kind", json::str(h.kind.as_str()))
        .put("width", h.width.to_string())
        .put("height", h.height.to_string())
        .put("bits", h.bits.to_string())
        .put("grey", h.grey.to_string())
        .put("ppi", json::float(h.ppi))
        .put("icc_len", h.icc.as_ref().map_or("null".into(), |i| i.len().to_string()))
        .put("profile", json::opt_str(profile.as_ref().ok().and_then(|p| p.as_deref())))
        .put("turn", h.turn.to_string())
        .put("how", json::str(&h.how))
        .put("streamable", h.streamable.to_string())
        .put("pages", count.pages.to_string());
    if count.more {
        o.put("more_pages", "true".into());
    }
    if count.pages > 1 {
        let sizes: Vec<String> = runs(pages)
            .map(|(first, last, a)| format!("{{\"from\":{first},\"to\":{last},\"width\":{},\"height\":{}}}", a.width, a.height))
            .collect();
        o.put("page_sizes", format!("[{}]", sizes.join(",")));
    }
    o.line()
}

pub fn run(i: &Info, trace: &mut Trace) -> i32 {
    let input = PathBuf::from(&i.input);
    trace.set("in", json::str(&input.to_string_lossy()));
    if cancel_asked() {
        crate::tell(words::CANCELLED);
        return EXIT_CANCELLED;
    }
    let t0 = Instant::now();
    let opened = Store::open(&input, Budget::now());
    trace.set_ms("open_ms", ms(t0, Instant::now()));
    let store = match opened {
        Ok(s) => s,
        Err(e) => {
            let f = failure(&e, Doing::Open, &name_of(&input));
            if i.json {
                let mut o = json::Obj::new();
                o.put("path", json::str(&input.to_string_lossy()));
                put_error(&mut o, &e, Doing::Open, &f);
                crate::say(&o.line());
            }
            crate::tell(&f.said);
            return f.exit;
        }
    };
    if cancel_asked() {
        crate::tell(words::CANCELLED);
        return EXIT_CANCELLED;
    }
    let h = store.header();
    trace.set("how", json::str(&h.how));
    let profile = profile_name(h.icc.as_deref());
    let (count, sizes) = pages(&store);
    let pages = (count, &sizes[..]);
    crate::say(&if i.json { json_line(h, pages, &profile) } else { plain(h, pages, &profile) });
    EXIT_DONE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_of_pages() {
        let of = |pages, width, height| Alike { pages, width, height };
        let all = |pages| Count { pages, more: false };
        assert_eq!(pages_line(all(1200), &[of(1200, 1728, 2200)]), "pages: 1,200, each 1,728 x 2,200 px");
        assert_eq!(pages_line(Count { more: true, ..all(1200) }, &[of(1200, 1728, 2200)]), "pages: 1,200 or more, each 1,728 x 2,200 px");
        let some = [of(1, 10, 20), of(3, 30, 40), of(1, 10, 20)];
        assert_eq!(pages_line(all(5), &some), "pages: 5: 1, 10 x 20 px; 2 to 4, each 30 x 40 px; 5, 10 x 20 px");
        assert!(pages_line(all(30), &[some[0]; 30]).ends_with("20, 10 x 20 px; and others"));
    }

    #[test]
    fn grouped_like_python() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1000), "1,000");
        assert_eq!(grouped(123456789), "123,456,789");
    }

    #[test]
    fn g_like_python() {
        // Values from Python's f"{x:g}".
        for (x, want) in [
            (300.0, "300"),
            (72.0, "72"),
            (299.9994, "299.999"),
            (299.99996, "300"),
            (0.5, "0.5"),
            (96.012, "96.012"),
            (999999.0, "999999"),
            (999999.5, "1e+06"),
            (25_400_000.0, "2.54e+07"),
            (1234567.0, "1.23457e+06"),
            (0.0001, "0.0001"),
            (0.00001234, "1.234e-05"),
            (1.0, "1"),
            (0.0, "0"),
        ] {
            assert_eq!(py_g(x), want, "{x}");
        }
    }
}
