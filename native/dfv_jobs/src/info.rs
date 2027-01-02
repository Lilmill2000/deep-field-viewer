//! What a picture is, from its header, as JSON: `info --json`'s object, and the
//! server's (PHASE2_DESIGN §7.2).

use std::time::Duration;

use dfv_engine::how::Count;
use dfv_engine::tiff::pages::{sizes, Alike};
use dfv_engine::{Header, Kind};

use crate::json;

/// How many pages a file has, and the sizes of them where there are several.
pub fn pages(h: &Header) -> (Count, Vec<Alike>) {
    /// (100,000 pages that the PC has not read lately take ten times as long.)
    const LOOK: Duration = Duration::from_secs(2);
    let open = Count { pages: h.pages, more: h.more_pages };
    if h.kind != Kind::Tiff || !(open.more || open.pages > 1) {
        return (open, Vec::new());
    }
    // (Opened a moment ago: what can't be read now has gone since.)
    let (sizes, count) = sizes(&h.file, LOOK).unwrap_or((Vec::new(), open));
    (count, if count.pages > 1 { sizes } else { Vec::new() })
}

/// Runs of pages of one size: the first and the last of each, from 1.
pub fn runs(pages: &[Alike]) -> impl Iterator<Item = (u32, u32, &Alike)> {
    let mut last = 0;
    pages.iter().map(move |alike| {
        let first = last + 1;
        last += alike.pages;
        (first, last, alike)
    })
}

/// The `--json` object of §7.2. `o`: what comes before, the picture's path (the server
/// tells none).
pub fn json_line(mut o: json::Obj, h: &Header, (count, pages): (Count, &[Alike]), profile: &Result<Option<String>, dfv_engine::Error>) -> String {
    o.put("kind", json::str(h.kind.as_str()))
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
