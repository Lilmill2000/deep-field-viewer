//! Every string the viewer window shows, verbatim (PHASE3_DESIGN Appendix A
//! and the toolbar table of §6.5). From `deep_field_viewer.py` unless marked
//! "new"; numbers in Python's formats (`{:,}`, `{:.1f}`, `{:.0f}`).
//! `tests_native/test_viewer_status.py` compares each with Appendix A and,
//! where the Python module defines it, with the Python constant itself.
//! (The command line's strings are `crate::words`.)

/// `APP_NAME` (28): the window title without a picture, every message box's title.
pub const APP_NAME: &str = "Deep Field Viewer";

/// The window title (2061): `{name} – Deep Field Viewer` (en dash), or the app's name.
pub fn title(name: Option<&str>) -> String {
    match name {
        Some(n) => format!("{n} \u{2013} {APP_NAME}"),
        None => APP_NAME.to_string(),
    }
}

/// The key held for a command, by its name: `ctrl!()` in a string made by `concat!`.
/// (What `Mods::ctrl` is, too.)
#[cfg(not(target_os = "macos"))]
macro_rules! ctrl {
    () => {
        "Ctrl"
    };
}
#[cfg(target_os = "macos")]
macro_rules! ctrl {
    () => {
        "Command"
    };
}
pub(in crate::viewer) use ctrl;

/// The canvas without a picture (597).
pub const EMPTY_CANVAS: &str = concat!("Open an image (", ctrl!(), "+O), or drop one here");

/// A picture held smaller than it is, whose part on screen there is no memory to read again.
pub const NOT_SHARP: &str = "There isn't enough free memory to show this part in full detail. Close other programs, then move or zoom the picture";

/// `VIEW_HINT` (52-53).
pub const VIEW_HINT: &str = concat!("Scroll to zoom  \u{b7}  drag to pan  \u{b7}  double-click for 100% / fit  \u{b7}  F fit, 1 = 100%  \u{b7}  C crop tool  \u{b7}  ", ctrl!(), "+S save as another format  \u{b7}  PgUp / PgDn other images");

/// 1861.
pub fn opening(name: &str) -> String {
    format!("Opening {name}\u{2026}")
}

/// 2062.
pub fn loading(name: &str) -> String {
    format!("Loading {name}\u{2026}")
}

/// 2101-2102: `Loaded {w:,} × {h:,} px in {took:.1f} s ({how}){note}`.
pub fn loaded(w: u64, h: u64, took: f64, how: &str, note: &str) -> String {
    format!("Loaded {} \u{d7} {} px in {:.1} s ({how}){note}", thousands(w), thousands(h), took)
}

/// 2097-2098: the note for a picture held reduced (`top` > 0; none at 0).
pub fn reduced_note(top: u8) -> String {
    if top == 0 {
        return String::new();
    }
    format!("  \u{b7}  too big for free memory: held at 1/{} resolution", 1u64 << top)
}

/// 2100, 254: the note when the screen converts the picture's colours.
pub fn converted_note(profile: &str) -> String {
    format!("  \u{b7}  {profile}, shown as sRGB")
}

/// The note for a file with pages (new).
pub const PAGE_KEYS: &str = concat!("  \u{b7}  ", ctrl!(), "+PgUp / PgDn other pages");

/// 2091: the status line after a load that failed part-way.
pub fn read_failed_line(name: &str) -> String {
    format!("Couldn't read {name}.")
}

/// 2093-2094: its message box (`plain_words(e, "read")` as `words`).
pub fn read_failed_box(name: &str, words: &str) -> String {
    format!("Couldn't read {name}:\n{words}")
}

/// 2042: a file that could not be opened (`plain_words(e, "open")` as `words`).
pub fn open_failed_box(name: &str, words: &str) -> String {
    format!("Can't open {name}:\n{words}")
}

/// A picture shown straight from its file, which another program has cut short
/// since (Linux, macOS; new).
#[cfg(unix)]
pub fn cut_short(name: &str) -> String {
    format!("Another program changed {name} while it was shown: part of the picture is gone.")
}

/// 1713: the status line's warning.
pub fn warning(name: &str, warning: &str) -> String {
    format!("\u{26a0} {name}: {warning}")
}

/// 1800: `  {zoom*100:.0f}%  `, empty without a picture.
pub fn zoom_label(zoom: Option<f64>) -> String {
    match zoom {
        Some(z) => format!("  {:.0}%  ", z * 100.0),
        None => String::new(),
    }
}

/// 1808-1821: `{x:,}, {y:,}`, then the pixel's numbers when its band is in
/// (`   RGB {r} {g} {b}`, or with screen conversion the shown numbers and
/// `   (in the file: {r} {g} {b})`), then two spaces. `None`: outside the
/// picture (empty).
pub fn pixel_label(at: Option<(u64, u64)>, file: Option<[u8; 3]>, shown: Option<[u8; 3]>) -> String {
    let Some((x, y)) = at else { return String::new() };
    let mut t = format!("{}, {}", thousands(x), thousands(y));
    match (file, shown) {
        (Some([r, g, b]), None) => t += &format!("   RGB {r} {g} {b}"),
        (Some([r, g, b]), Some([sr, sg, sb])) => t += &format!("   RGB {sr} {sg} {sb}   (in the file: {r} {g} {b})"),
        _ => {}
    }
    t + "  "
}

/// The previous / next arrows' tooltips (349).
pub const ARROW_PREV_TIP: &str = "Previous image (PgUp)";
pub const ARROW_NEXT_TIP: &str = "Next image (PgDown)";

/// What a toolbar button does (the actions of `_build_toolbar`, 1393-1408).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    Open,
    SaveAs,
    Previous,
    Next,
    Fit,
    OneToOne,
    ZoomOut,
    ZoomIn,
    Crop,
    FullScreen,
    PageBack,
    PageOn,
    Smoothing,
}

/// One item of the toolbar: a button or a separator.
#[derive(Clone, Copy, Debug)]
pub struct Tool {
    /// The action's text (`QAction.text()`); None for a separator.
    pub text: Option<&'static str>,
    /// `{tip} ({keys})` (`action()`, 1386).
    pub tip: &'static str,
    pub keys: &'static [&'static str],
    pub checkable: bool,
    pub act: Option<Act>,
}

const fn button(text: &'static str, tip: &'static str, keys: &'static [&'static str], act: Act) -> Tool {
    Tool { text: Some(text), tip, keys, checkable: false, act: Some(act) }
}

const SEPARATOR: Tool = Tool { text: None, tip: "", keys: &[], checkable: false, act: None };

/// The toolbar, left to right (§6.5).
pub const TOOLBAR: [Tool; 12] = [
    button("Open\u{2026}", concat!("Open an image (", ctrl!(), "+O)"), &[concat!(ctrl!(), "+O")], Act::Open),
    button("Save as\u{2026}", concat!("Save the whole image in another format (", ctrl!(), "+S)"), &[concat!(ctrl!(), "+S")], Act::SaveAs),
    button("\u{25c0}", "Previous image in the folder (PgUp)", &["PgUp"], Act::Previous),
    button("\u{25b6}", "Next image in the folder (PgDown)", &["PgDown"], Act::Next),
    SEPARATOR,
    button("Fit", "Fit the whole image in the window (F, 0)", &["F", "0"], Act::Fit),
    button("100%", "One image pixel per screen pixel (1)", &["1"], Act::OneToOne),
    button("\u{2212}", "Zoom out (-)", &["-"], Act::ZoomOut),
    button("+", "Zoom in (+, =)", &["+", "="], Act::ZoomIn),
    SEPARATOR,
    Tool { text: Some("Crop / export"), tip: "Show or hide the crop tool (C)", keys: &["C"], checkable: true, act: Some(Act::Crop) },
    button("Full screen", "Full screen (F11)", &["F11"], Act::FullScreen),
];

/// The arrows beside "Page 2 of 5", in the status bar and in the full-screen bar (new).
/// Their numbers follow the toolbar's.
pub const PAGE_TURNS: [Tool; 2] = [
    button("\u{25c0}", concat!("Previous page of this file (", ctrl!(), "+PgUp; the first: ", ctrl!(), "+Home)"), &[concat!(ctrl!(), "+PgUp"), "Shift+PgUp"], Act::PageBack),
    button("\u{25b6}", concat!("Next page of this file (", ctrl!(), "+PgDn; the last: ", ctrl!(), "+End)"), &[concat!(ctrl!(), "+PgDn"), "Shift+PgDn"], Act::PageOn),
];

/// The switch of the toolbar and of the full-screen bar, there while the picture is
/// enlarged (new): smooth, or hard pixels. What it shows says which (`smoothing`).
pub const SMOOTHING: Tool = Tool {
    text: Some("Smoothing"),
    tip: "Smooth this picture, or show its pixels as squares. The next picture starts as the settings say (S)",
    keys: &["S"],
    checkable: true,
    act: Some(Act::Smoothing),
};
/// Its number: after those of `PAGE_TURNS`.
pub const SMOOTHING_AT: usize = TOOLBAR.len() + PAGE_TURNS.len();

pub fn smoothing(on: bool) -> &'static str {
    if on { "Smoothing: on" } else { "Smoothing: off" }
}

/// Item `i` of the toolbar, or after its last one those of `PAGE_TURNS`, then `SMOOTHING`.
pub fn tool(i: usize) -> Option<&'static Tool> {
    TOOLBAR.iter().chain(&PAGE_TURNS).chain([&SMOOTHING]).nth(i)
}

/// The text a tool button shows for an action's text: Qt's `iconText()`
/// (what a text-only `QToolButton` draws) drops a trailing `...` or `…`, so
/// `Open…` is shown as `Open` (measured: the button is 43 px, `Open`'s 29
/// plus 14 of padding).
pub fn shown(text: &str) -> &str {
    text.strip_suffix('\u{2026}').or_else(|| text.strip_suffix("...")).unwrap_or(text)
}

/// The line in the window's own menu, with its key behind a tab as Windows wants it (new).
#[cfg_attr(not(windows), allow(dead_code))]
pub const SETTINGS_LINE: &str = concat!("Settings\u{2026}\t", ctrl!(), "+,");

/// The full-screen bar's exit button and its tooltip (2232-2233).
pub const EXIT_FULL_SCREEN: &str = "\u{2715}  Exit full screen";
pub const EXIT_FULL_SCREEN_TIP: &str = "Leave full screen (Esc, F11)";

/// The open dialog (1829-1830).
pub const OPEN_TITLE: &str = "Open image";
pub fn open_filter(patterns: &str) -> String {
    format!("Images ({patterns})")
}
pub const ALL_FILES: &str = "All files (*.*)";

/// What C and Ctrl+S say over a RAW's preview (new).
pub const CROP_WAITS_FOR_RAW: &str = "Opening the crop tool once the RAW data is in\u{2026}";
pub const SAVE_AS_WAITS_FOR_RAW: &str = "Opening Save as once the RAW data is in\u{2026}";

/// The RAW preview's chip, its tooltip and the status line while the RAW data is
/// read (§12b; new).
pub const RAW_CHIP: &str = "preview";
pub const RAW_CHIP_TIP: &str = "The JPEG the camera put into this RAW file. The RAW data is read when you zoom in past 100%, crop, save or export. Its colours and brightness can differ a little.";
pub fn raw_preview_message(name: &str) -> String {
    format!("Loading {name}\u{2026}  \u{b7}  showing the camera's preview")
}

/// The Loaded line of a RAW shown by its preview (P6-V13): `how`, and the note.
pub fn raw_preview_how(how: &str) -> String {
    format!("the camera's preview, {how}")
}
pub const RAW_RESTS: &str = "  \u{b7}  zoom in past 100% for the RAW data";
/// The same where the RAW picture is a smaller one than the preview.
pub fn raw_is_smaller(w: u64, h: u64) -> String {
    format!("  \u{b7}  the RAW picture has {} \u{d7} {} px", thousands(w), thousands(h))
}
/// The note of the RAW picture itself, once it has taken the preview's place.
pub const RAW_DEVELOPED: &str = "  \u{b7}  RAW data: colours can differ from the camera's preview";

/// Python's `{:,}`: thousands separated by commas.
pub fn thousands(n: u64) -> String {
    let d = n.to_string();
    let mut out = String::with_capacity(d.len() + d.len() / 3);
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Every string above with fixed sample values, for the test pipe's `words`
/// (the test renders Appendix A's templates with the same values in Python).
pub fn samples() -> Vec<(&'static str, String)> {
    let n = "cut.png";
    let mut v: Vec<(&'static str, String)> = vec![
        ("app_name", APP_NAME.into()),
        ("title_empty", title(None)),
        ("title", title(Some(n))),
        ("empty_canvas", EMPTY_CANVAS.into()),
        ("view_hint", VIEW_HINT.into()),
        ("opening", opening(n)),
        ("loading", loading(n)),
        ("loaded", loaded(12_345, 678, 1.25, "libspng", "")),
        ("loaded_noted", loaded(1_234_567, 89, 0.05, "zune-jpeg", &converted_note("Adobe RGB (1998)"))),
        ("converted_note", converted_note("Display P3")),
        ("read_failed_line", read_failed_line(n)),
        ("read_failed_box", read_failed_box(n, "{words}")),
        ("open_failed_box", open_failed_box(n, "{words}")),
        ("warning", warning(n, "{warning}")),
        ("arrow_prev_tip", ARROW_PREV_TIP.into()),
        ("arrow_next_tip", ARROW_NEXT_TIP.into()),
        ("exit_full_screen", EXIT_FULL_SCREEN.into()),
        ("exit_full_screen_tip", EXIT_FULL_SCREEN_TIP.into()),
        ("open_title", OPEN_TITLE.into()),
        ("open_filter", open_filter("{patterns}")),
        ("all_files", ALL_FILES.into()),
        ("crop_waits_for_raw", CROP_WAITS_FOR_RAW.into()),
        ("save_as_waits_for_raw", SAVE_AS_WAITS_FOR_RAW.into()),
        ("raw_chip", RAW_CHIP.into()),
        ("raw_chip_tip", RAW_CHIP_TIP.into()),
        ("raw_preview_message", raw_preview_message(n)),
        ("raw_preview_loaded", loaded(5_184, 3_456, 0.05, &raw_preview_how("libjpeg-turbo"), RAW_RESTS)),
        ("raw_is_smaller", raw_is_smaller(2_880, 1_920)),
        ("raw_developed", RAW_DEVELOPED.into()),
        ("pixel_none", pixel_label(None, None, None)),
        ("pixel_at", pixel_label(Some((1234, 56)), None, None)),
        ("pixel_rgb", pixel_label(Some((1234, 56)), Some([1, 22, 255]), None)),
        ("pixel_shown", pixel_label(Some((12_345_678, 0)), Some([1, 22, 255]), Some([3, 20, 250]))),
        ("zoom_none", zoom_label(None)),
    ];
    for (key, z) in ZOOM_SAMPLES {
        v.push((key, zoom_label(Some(z))));
    }
    v
}

/// Zooms for the zoom label's samples: halves (Python rounds them to even),
/// the limits, and some that are not exact in binary.
pub const ZOOM_SAMPLES: [(&str, f64); 9] = [
    ("zoom_0", 0.125),
    ("zoom_1", 0.135),
    ("zoom_2", 0.005),
    ("zoom_3", 0.015),
    ("zoom_4", 1.0),
    ("zoom_5", 64.0),
    ("zoom_6", 1.0 / 3.0),
    ("zoom_7", 0.025),
    ("zoom_8", 0.0001),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_number_formats() {
        // The values are Python's own: f"{n:,}", f"{x:.1f}", f"{x:.0f}".
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(thousands(12_345), "12,345");
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(thousands(u64::MAX), "18,446,744,073,709,551,615");
        for (x, py) in [(1.25, "1.2"), (0.05, "0.1"), (0.25, "0.2"), (0.35, "0.3"), (2.675, "2.7"), (0.0, "0.0"), (12.95, "12.9")] {
            assert_eq!(format!("{x:.1}"), py, "{x}");
        }
        for (z, py) in [(0.125, "12"), (0.135, "14"), (0.005, "0"), (0.015, "2"), (1.0 / 3.0, "33"), (0.025, "2"), (0.0001, "0")] {
            assert_eq!(zoom_label(Some(z)), format!("  {py}%  "), "{z}");
        }
    }

    /// Ctrl is Command on a Mac: what names the key does so by `ctrl!()`, in every
    /// text of the viewer.
    #[test]
    fn no_text_says_ctrl_on_a_mac() {
        fn look(dir: &std::path::Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if path.is_dir() && name != "tests" {
                    look(&path, found);
                } else if name.ends_with(".rs") && !name.ends_with("tests.rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    let shipped = text.split("#[cfg(test)]\nmod tests {").next().unwrap();
                    let lines = shipped.lines().filter(|l| !l.trim_start().starts_with("//"));
                    let code = lines.map(|l| l.split(" // ").next().unwrap());
                    found.extend(code.filter(|l| l.contains("Ctrl+") && !l.contains("assert")).map(|l| format!("{name}: {}", l.trim())));
                }
            }
        }
        let mut found = Vec::new();
        look(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/viewer"), &mut found);
        assert!(found.is_empty(), "{found:#?}");
        let key = if cfg!(target_os = "macos") { "Command" } else { "Ctrl" };
        assert_eq!(PAGE_KEYS, format!("  \u{b7}  {key}+PgUp / PgDn other pages"));
        assert_eq!(PAGE_TURNS.map(|t| t.keys[0].split('+').next().unwrap()), [key; 2]);
    }

    #[test]
    fn templates() {
        assert_eq!(title(Some("a.png")), "a.png \u{2013} Deep Field Viewer");
        assert_eq!(loaded(320, 240, 0.04, "libspng", ""), "Loaded 320 \u{d7} 240 px in 0.0 s (libspng)");
        assert_eq!(pixel_label(Some((1234, 5)), Some([1, 2, 3]), None), "1,234, 5   RGB 1 2 3  ");
        assert_eq!(pixel_label(None, Some([1, 2, 3]), None), "");
        assert_eq!(shown("Open\u{2026}"), "Open");
        assert_eq!(shown("Save as\u{2026}"), "Save as");
        assert_eq!(shown("Fit"), "Fit");
        assert_eq!(TOOLBAR.iter().filter(|t| t.text.is_some()).count(), 10);
    }
}
