//! `%LOCALAPPDATA%\DeepFieldViewer\window.ini` (PHASE3_DESIGN §10.1): the
//! window's place and the viewer's own switches, read before the window is
//! made (one small file read, parsed in place), and written on close
//! (`WM_CLOSE`; never in full screen or under `DFV_TEST_SIZE`) to a `.part`
//! file moved over the old one with `MoveFileExW`. Unknown keys and sections
//! are kept on rewrite. The tools' sections, `[export]` and `[preview]` (P6-V3),
//! are read when a tool asks for them and written with the place; what their
//! lines mean only the tools know. The Python app's registry settings
//! (`HKCU\Software\DeepFieldViewer\Viewer`, §10.2) are never read or written.
//! On the other systems the file is in `os::dirs().settings`.
//!
//! ```text
//! [window]
//! version=1
//! left=213
//! top=97
//! right=1847
//! bottom=1042
//! maximized=1
//! dpi=96
//! [view]
//! fade=off
//! prefetch=on
//! smooth=on
//! [export]
//! format=jpeg
//! quality/jpeg=92
//! ```

use super::render::Rect;
#[cfg(windows)]
pub use window::{default_client, from_placement};

/// A saved place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Saved {
    /// The window's own rectangle on the desktop when it isn't maximised
    /// (`WINDOWPLACEMENT.rcNormalPosition`).
    pub normal: Rect,
    pub maximized: bool,
    /// The window's DPI when saved (recorded; Windows rescales a placement
    /// restored on a monitor of another DPI itself).
    pub dpi: u32,
}

/// What window.ini says (each part None or default when it is missing or
/// can't be used).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Settings {
    pub saved: Option<Saved>,
    /// `[view] fade=windows` (or `fade=on`): keep Windows' fade-in on this
    /// window. Missing or `fade=off`: the default, no fade (SPEED_PLAN §8
    /// decision 7, decided 2026-12-13: `DWMWA_TRANSITIONS_FORCEDISABLED`).
    pub fade_on: bool,
    /// `[view] prefetch=off` (section 9, P3-10).
    #[allow(dead_code)]
    pub prefetch_off: bool,
    /// `[view] smooth=off`: an enlarged picture shows its pixels as squares.
    pub smooth_off: bool,
}

/// Parse the file's text. Unknown sections and keys are ignored (and kept
/// on rewrite, P3-8); a `[window]` part is used only when its version is 1
/// and its rectangle is a real one.
pub fn parse(text: &str) -> Settings {
    let mut section = "";
    let (mut version, mut maximized, mut dpi) = (None, false, 96u32);
    let mut r: [Option<i32>; 4] = [None; 4];
    let mut s = Settings::default();
    for line in text.lines() {
        let line = line.trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = match name.trim() {
                "window" => "window",
                "view" => "view",
                _ => "",
            };
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let (key, value) = (key.trim(), value.trim());
        match (section, key) {
            ("window", "version") => version = value.parse::<u32>().ok(),
            ("window", "left") => r[0] = value.parse().ok(),
            ("window", "top") => r[1] = value.parse().ok(),
            ("window", "right") => r[2] = value.parse().ok(),
            ("window", "bottom") => r[3] = value.parse().ok(),
            ("window", "maximized") => maximized = value == "1",
            ("window", "dpi") => dpi = value.parse().ok().filter(|d| (48..=960).contains(d)).unwrap_or(96),
            ("view", "fade") => s.fade_on = value.eq_ignore_ascii_case("windows") || value.eq_ignore_ascii_case("on"),
            ("view", "prefetch") => s.prefetch_off = value.eq_ignore_ascii_case("off"),
            ("view", "smooth") => s.smooth_off = value.eq_ignore_ascii_case("off"),
            _ => {}
        }
    }
    if let (Some(1), [Some(left), Some(top), Some(right), Some(bottom)]) = (version, r) {
        let long = |from: i32, to: i32| to.checked_sub(from).filter(|n| *n > 0);
        if let (Some(w), Some(h)) = (long(left, right), long(top, bottom)) {
            s.saved = Some(Saved { normal: Rect { x: left, y: top, w, h }, maximized, dpi });
        }
    }
    s
}

/// The folder of the native viewer's own files: `%LOCALAPPDATA%\DeepFieldViewer`
/// (Python's `DATA_DIR`, deep_field_viewer.py:32).
#[cfg(windows)]
pub fn data_dir() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?;
    Some(std::path::PathBuf::from(base).join("DeepFieldViewer"))
}

#[cfg(not(windows))]
pub fn data_dir() -> Option<std::path::PathBuf> {
    super::os::dirs().map(|d| d.settings)
}

/// Read window.ini (one small read; missing or unreadable: the defaults).
/// A saved rectangle that is on no monitor now is dropped.
pub fn read() -> Settings {
    folder().map_or_else(Settings::default, |d| read_in(&d))
}

/// Where window.ini is.
#[cfg(not(test))]
fn folder() -> Option<std::path::PathBuf> {
    data_dir()
}

/// In a test only where it says (`FOLDER`): never the user's own.
#[cfg(test)]
fn folder() -> Option<std::path::PathBuf> {
    FOLDER.with_borrow(Clone::clone)
}

#[cfg(test)]
thread_local! {
    pub static FOLDER: std::cell::RefCell<Option<std::path::PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// The file's text; empty when it is missing. None: it is there, but can't be
/// read now or is too big for a settings file.
fn text_in(dir: &std::path::Path) -> Option<String> {
    match std::fs::read(dir.join("window.ini")) {
        Ok(b) => (b.len() <= 64 * 1024).then(|| String::from_utf8_lossy(&b).into()),
        Err(e) => (e.kind() == std::io::ErrorKind::NotFound).then(String::new),
    }
}

/// The name in a section's header line.
#[inline(never)]
fn header(line: &str) -> Option<&str> {
    line.trim_start_matches('\u{feff}').trim().strip_prefix('[')?.strip_suffix(']').map(str::trim)
}

/// The lines of section `name` as they are in window.ini now, but for comments:
/// key and value.
pub fn section(name: &str) -> Vec<(String, String)> {
    folder().map_or_else(Vec::new, |d| lines_of(&text_in(&d).unwrap_or_default(), name))
}

fn lines_of(text: &str, name: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in text.lines().map(str::trim) {
        if let Some(h) = header(line) {
            inside = h == name;
        } else if inside && !line.starts_with([';', '#']) {
            out.extend(line.split_once('=').map(|(k, v)| (k.trim().into(), v.trim().into())));
        }
    }
    out
}

/// `read` from the folder `dir`.
pub fn read_in(dir: &std::path::Path) -> Settings {
    let mut s = parse(&text_in(dir).unwrap_or_default());
    s.saved = s.saved.filter(|saved| on_a_monitor(&saved.normal));
    s
}

/// The off-screen guard: whether any monitor now holds part of `r`. A place
/// saved on a monitor that is gone gives the default placement.
#[cfg(windows)]
use window::on_a_monitor;

/// (Before the window library has started nobody can tell: `os::winit` looks
/// when it makes the window.)
#[cfg(not(windows))]
fn on_a_monitor(_: &Rect) -> bool {
    true
}

/// The new text of window.ini: `old` with `[window]`'s own keys replaced by
/// `s` (written right after its first `[window]` header, or in a `[window]`
/// section put first when there is none); every other line kept as it was.
pub fn render(old: &str, s: &Saved) -> String {
    let r = s.normal;
    let ours = [
        ("version", 1),
        ("left", r.x),
        ("top", r.y),
        ("right", r.x + r.w),
        ("bottom", r.y + r.h),
        ("maximized", s.maximized as i32),
        ("dpi", s.dpi as i32),
    ];
    let ours: Vec<_> = ours.iter().map(|(key, v)| (key.to_string(), v.to_string())).collect();
    match with_lines(old, "window", &ours) {
        (text, true) => text,
        (text, false) => with_lines(&("[window]\n".to_string() + &text), "window", &ours).0,
    }
}

/// `render` for a tool's section: put at the end when there is none.
fn render_section(old: &str, name: &str, lines: &[(String, String)]) -> String {
    match with_lines(old, name, lines) {
        (text, true) => text,
        // (Its header first, then as above.)
        (text, false) => with_lines(&[&text, "[", name, "]\n"].concat(), name, lines).0,
    }
}

/// `old` with `lines` right after the first header of section `name`, in place
/// of those with the same keys; and whether there was such a header.
fn with_lines(old: &str, name: &str, lines: &[(String, String)]) -> (String, bool) {
    let mut out = String::new();
    let mut inside = false;
    let mut wrote = false;
    for line in old.trim_start_matches('\u{feff}').lines() {
        if let Some(h) = header(line) {
            inside = h == name;
        } else if inside && line.split_once('=').is_some_and(|(key, _)| lines.iter().any(|l| l.0 == key.trim())) {
            continue;
        }
        out.push_str(line);
        out.push('\n');
        if inside && !wrote {
            for (key, value) in lines {
                // (One line each, whatever a tool gives.)
                let line = [key.as_str(), "=", value].concat();
                out.extend(line.chars().map(|c| if c.is_control() { ' ' } else { c }));
                out.push('\n');
            }
            wrote = true;
        }
    }
    (out, wrote)
}

/// Write the place, if there is one, and the tools' sections to window.ini:
/// `window.ini.part` first, then moved over the old file. Gives whether it was
/// written; a failure is ignored by the caller (it is a convenience).
pub fn write(place: Option<&Saved>, sections: &[(&'static str, Vec<(String, String)>)]) -> bool {
    folder().is_some_and(|d| write_in(&d, place, sections))
}

/// `write` into the folder `dir` (made if missing).
pub fn write_in(dir: &std::path::Path, place: Option<&Saved>, sections: &[(&'static str, Vec<(String, String)>)]) -> bool {
    let path = dir.join("window.ini");
    let part = dir.join("window.ini.part");
    // (What others wrote there is not ours to lose.)
    let Some(mut text) = text_in(dir) else { return false };
    if let Some(s) = place {
        text = render(&text, s);
    }
    for (name, lines) in sections {
        text = render_section(&text, name, lines);
    }
    if std::fs::create_dir_all(dir).is_err() || std::fs::write(&part, text.as_bytes()).is_err() {
        let _ = std::fs::remove_file(&part);
        return false;
    }
    #[cfg(windows)]
    let moved = window::replace(&part, &path);
    #[cfg(not(windows))]
    let moved = std::fs::rename(&part, &path).is_ok();
    if !moved {
        let _ = std::fs::remove_file(&part);
    }
    moved
}

/// 85% of `area`, centred (Qt: `resize(int(w * 0.85), int(h * 0.85))`, then
/// `move(area.center() - rect().center())`).
pub fn centred(area: Rect) -> Rect {
    let (w, h) = ((area.w as f64 * 0.85) as i32, (area.h as f64 * 0.85) as i32);
    // QRect::center() of a w-wide rect at x is x + (w - 1) / 2 (integer).
    let x = area.x + (area.w - 1) / 2 - (w - 1) / 2;
    let y = area.y + (area.h - 1) / 2 - (h - 1) / 2;
    Rect { x, y, w, h }
}

/// Windows' side: its screens, and its way to replace a file.
#[cfg(windows)]
mod window {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{MonitorFromRect, MONITOR_DEFAULTTONULL};
    use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH};
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETWORKAREA, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED,
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED,
    };

    use super::{centred, Saved};
    use crate::viewer::os::win::{rect, rect_of};
    use crate::viewer::render::Rect;

    /// `MonitorFromRect(..., MONITOR_DEFAULTTONULL)`.
    pub(super) fn on_a_monitor(r: &Rect) -> bool {
        // SAFETY: a RECT to read.
        !unsafe { MonitorFromRect(&rect(*r), MONITOR_DEFAULTTONULL) }.is_invalid()
    }

    /// What `GetWindowPlacement` says, as saved: the normal rectangle, and
    /// maximised when shown so (or minimised from maximised).
    pub fn from_placement(wp: &WINDOWPLACEMENT, dpi: u32) -> Saved {
        let cmd = wp.showCmd as i32;
        let maximized = cmd == SW_SHOWMAXIMIZED.0
            || (cmd == SW_SHOWMINIMIZED.0 && wp.flags.0 & WPF_RESTORETOMAXIMIZED.0 != 0);
        Saved { normal: rect_of(wp.rcNormalPosition), maximized, dpi }
    }

    /// Move `from` over `to`, on the disk when this returns.
    pub(super) fn replace(from: &Path, to: &Path) -> bool {
        let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain(Some(0)).collect() };
        let (from, to) = (wide(from), wide(to));
        // SAFETY: two NUL-terminated paths.
        unsafe {
            MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)
        }
        .is_ok()
    }

    /// The primary monitor's work area.
    pub(super) fn work_area() -> Rect {
        let mut area = RECT { left: 0, top: 0, right: 1280, bottom: 800 };
        // SAFETY: SPI_GETWORKAREA writes one RECT.
        unsafe {
            let _ = SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some((&mut area as *mut RECT).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
        }
        rect_of(area)
    }

    /// The first-run client rectangle (`Main.__init__`, deep_field_viewer.py:1365-1369):
    /// 85% of the primary monitor's work area each way, centred on it.
    pub fn default_client() -> Rect {
        centred(work_area())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_whole_file() {
        let s = parse("[window]\nversion=1\nleft=213\ntop=97\nright=1847\nbottom=1042\nmaximized=1\ndpi=144\n[view]\nfade=windows\nprefetch=on\n");
        assert_eq!(
            s,
            Settings {
                saved: Some(Saved { normal: rect(213, 97, 1847, 1042), maximized: true, dpi: 144 }),
                fade_on: true,
                prefetch_off: false,
                smooth_off: false,
            }
        );
    }

    #[test]
    fn switches_and_spacing() {
        let s = parse("\u{feff}; comment\r\n[view]\r\n fade = OFF \r\nprefetch=off\r\n[other]\r\nfade=windows\r\n");
        assert!(!s.fade_on && s.prefetch_off && s.saved.is_none());
        assert!(parse("[view]\nfade=windows\n").fade_on);
        assert!(parse("[view]\nfade = ON\n").fade_on);
        // Smooth unless it says otherwise.
        assert!(parse("[view]\nsmooth = Off\n").smooth_off);
        assert!(!["", "[view]\nsmooth=on\n", "[view]\nsmooth=\n", "smooth=off\n"].iter().any(|t| parse(t).smooth_off));
        // The default (decision 7): no fade.
        assert!(!parse("").fade_on);
        assert!(!parse("[view]\nfade=off\n").fade_on);
        // A key outside its section does nothing.
        assert!(!parse("fade=windows\n").fade_on);
        assert!(!parse("[window]\nfade=windows\n").fade_on);
    }

    #[test]
    fn unusable_places_are_dropped() {
        let place = |v: &str, r: &str| parse(&format!("[window]\n{v}{r}"));
        let good = "left=0\ntop=0\nright=800\nbottom=600\n";
        assert!(place("version=1\n", good).saved.is_some());
        assert!(place("version=2\n", good).saved.is_none(), "another version");
        assert!(place("", good).saved.is_none(), "no version");
        assert!(place("version=1\n", "left=0\ntop=0\nright=800\n").saved.is_none(), "no bottom");
        assert!(place("version=1\n", "left=900\ntop=0\nright=800\nbottom=600\n").saved.is_none(), "empty");
        assert!(place("version=1\n", "left=-2147483648\ntop=0\nright=2147483647\nbottom=600\n").saved.is_none(), "no width");
        assert!(place("version=1\n", "left=a\ntop=0\nright=800\nbottom=600\n").saved.is_none(), "not a number");
        let s = place("version=1\nmaximized=0\ndpi=5\n", "left=-7\ntop=-7\nright=800\nbottom=600\n").saved.unwrap();
        assert_eq!((s.maximized, s.dpi, s.normal.x), (false, 96, -7));
        assert_eq!(parse(""), Settings::default());
        assert_eq!(parse("garbage\n[[[\n=\n"), Settings::default());
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect { x: left, y: top, w: right - left, h: bottom - top }
    }

    #[test]
    fn render_writes_the_place_and_reads_back() {
        let s = Saved { normal: rect(213, 97, 1847, 1042), maximized: true, dpi: 144 };
        let text = render("", &s);
        assert_eq!(text, "[window]\nversion=1\nleft=213\ntop=97\nright=1847\nbottom=1042\nmaximized=1\ndpi=144\n");
        assert_eq!(parse(&text).saved, Some(s));
        let s = Saved { normal: rect(-7, -7, 800, 600), maximized: false, dpi: 96 };
        assert_eq!(parse(&render("", &s)).saved, Some(s));
    }

    #[test]
    fn render_keeps_unknown_keys_and_sections() {
        let old = "\u{feff}; mine\r\n[view]\r\nfade=windows\r\nprefetch=off\r\n[window]\r\nversion=1\r\nleft=1\r\ncolour=blue\r\n\
                   top=2\r\nright=300\r\nbottom=400\r\nmaximized=1\r\ndpi=120\r\n[extra]\r\nleft=keep\r\n";
        let s = Saved { normal: rect(10, 20, 810, 620), maximized: false, dpi: 96 };
        let text = render(old, &s);
        assert_eq!(
            text,
            "; mine\n[view]\nfade=windows\nprefetch=off\n[window]\nversion=1\nleft=10\ntop=20\nright=810\nbottom=620\n\
             maximized=0\ndpi=96\ncolour=blue\n[extra]\nleft=keep\n"
        );
        let back = parse(&text);
        assert_eq!(back.saved, Some(s));
        assert!(back.fade_on && back.prefetch_off, "the [view] switches are kept");
        // Rendering again changes nothing.
        assert_eq!(render(&text, &s), text);
        // No [window] section: one is put first, the rest kept.
        assert_eq!(
            render("[view]\nfade=windows\n", &s),
            "[window]\nversion=1\nleft=10\ntop=20\nright=810\nbottom=620\nmaximized=0\ndpi=96\n[view]\nfade=windows\n"
        );
        // A second [window] section loses our keys but keeps its others.
        let twice = render("[window]\nleft=5\n[window]\nleft=6\nx=1\n", &s);
        assert_eq!(twice.matches("left=").count(), 1);
        assert!(twice.ends_with("[window]\nx=1\n"));
    }

    #[cfg(windows)]
    #[test]
    fn placement_to_saved() {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::{
            SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SW_SHOWNORMAL, WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED,
        };
        let mut wp = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            showCmd: SW_SHOWMAXIMIZED.0 as u32,
            rcNormalPosition: RECT { left: 1, top: 2, right: 3, bottom: 4 },
            ..Default::default()
        };
        assert_eq!(from_placement(&wp, 120), Saved { normal: rect(1, 2, 3, 4), maximized: true, dpi: 120 });
        wp.showCmd = SW_SHOWNORMAL.0 as u32;
        assert!(!from_placement(&wp, 96).maximized);
        // Minimised: maximised only if it goes back to maximised.
        wp.showCmd = SW_SHOWMINIMIZED.0 as u32;
        assert!(!from_placement(&wp, 96).maximized);
        wp.flags = WPF_RESTORETOMAXIMIZED;
        assert!(from_placement(&wp, 96).maximized);
    }

    #[cfg(windows)]
    #[test]
    fn the_off_screen_guard() {
        let area = window::work_area();
        assert!(on_a_monitor(&centred(area)), "the default place is on a monitor");
        assert!(on_a_monitor(&default_client()));
        assert!(!on_a_monitor(&rect(-60000, -60000, -58800, -59200)), "far off every monitor");
        assert!(!on_a_monitor(&rect(60000, 60000, 61200, 60800)));
        // Partly on a monitor counts as on it (Windows moves it the rest of the way).
        assert!(on_a_monitor(&rect(area.x - 500, area.y + 10, area.x + 50, area.y + 400)));
    }

    #[test]
    fn write_then_read_in_a_scratch_folder() {
        let scratch = std::env::temp_dir().join(format!("dfv-placement-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        let dir = scratch.join("DeepFieldViewer");
        // The folder is made when missing.
        let s = Saved { normal: rect(60, 40, 860, 640), maximized: true, dpi: 96 };
        assert!(write_in(&dir, Some(&s), &[]));
        assert_eq!(read_in(&dir).saved, Some(s));
        std::fs::write(dir.join("window.ini"), "[view]\nfade=windows\n[mine]\na=b\n").unwrap();
        assert!(write_in(&dir, Some(&s), &[]));
        let back = read_in(&dir);
        let text = std::fs::read_to_string(dir.join("window.ini")).unwrap();
        let part_left = dir.join("window.ini.part").exists();
        // An off-screen place reads back as none (the default placement).
        assert!(write_in(&dir, Some(&Saved { normal: rect(-60000, -60000, -58800, -59200), maximized: false, dpi: 96 }), &[]));
        let off = read_in(&dir);
        let _ = std::fs::remove_dir_all(&scratch);
        assert!(!part_left, "the .part file is moved, not left");
        assert_eq!(back.saved, Some(s));
        assert!(back.fade_on);
        assert!(text.ends_with("[mine]\na=b\n"), "{text}");
        #[cfg(windows)]
        assert_eq!(off.saved, None);
        assert!(off.fade_on);
    }

    /// The tools' sections: only the keys given are new, all else stays.
    #[test]
    fn a_tools_section() {
        let given = |all: &[(&str, &str)]| all.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Vec<_>>();
        let old = "\u{feff}[view]\r\nfade=windows\r\n[export]\r\n; mine\r\nquality/JPEG = 80\r\nlater=x=y\r\nformat=PNG\r\n\r\n[later]\r\nformat=1\r\n[ export ]\r\nformat=BMP\r\n";
        assert_eq!(lines_of(old, "export"), given(&[("quality/JPEG", "80"), ("later", "x=y"), ("format", "PNG"), ("format", "BMP")]));
        assert_eq!(lines_of(old, "preview"), []);
        let new = given(&[("format", "TIFF"), ("quality/JPEG", "91"), ("bad", "two\nlines")]);
        let text = render_section(old, "export", &new);
        assert_eq!(
            text,
            "[view]\nfade=windows\n[export]\nformat=TIFF\nquality/JPEG=91\nbad=two lines\n; mine\nlater=x=y\n\n[later]\nformat=1\n[ export ]\n"
        );
        assert_eq!(render_section(&text, "export", &new), text);
        // No such section yet: at the end, with nothing else moved.
        let text = render_section(&text, "preview", &given(&[("side", "true")]));
        assert!(text.ends_with("[ export ]\n[preview]\nside=true\n"), "{text}");
        assert_eq!(render_section("", "preview", &given(&[("side", "true")])), "[preview]\nside=true\n");
    }

    /// A file that is there but can't be read, or is too big to be one of ours,
    /// isn't written over.
    #[test]
    fn what_cannot_be_read_is_not_lost() {
        let dir = std::env::temp_dir().join(format!("dfv-placement-locked-{}", std::process::id()));
        // (A folder of that name: no system reads it as a file.)
        std::fs::create_dir_all(dir.join("window.ini")).unwrap();
        assert!(!write_in(&dir, None, &[("export", Vec::new())]));
        assert_eq!(read_in(&dir), Settings::default());
        assert!(!dir.join("window.ini.part").exists());
        std::fs::remove_dir(dir.join("window.ini")).unwrap();
        let place = Saved { normal: rect(60, 40, 860, 640), maximized: false, dpi: 96 };
        for (long, kept) in [(65_000, true), (70_000, false)] {
            let mut text = format!("[mine]\na=1\n; {}\n", "x".repeat(long));
            std::fs::write(dir.join("window.ini"), &text).unwrap();
            assert_eq!(write_in(&dir, Some(&place), &[]), kept, "{long}");
            if kept {
                text = render(&text, &place);
            }
            assert!(std::fs::read_to_string(dir.join("window.ini")).unwrap() == text, "{long}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn default_is_85_percent_centred() {
        // A 2560 x 1392 work area (taskbar at the bottom).
        let r = centred(rect(0, 0, 2560, 1392));
        assert_eq!(r, Rect { x: 1279 - 1087, y: 695 - 591, w: 2176, h: 1183 });
        // On a work area that does not start at 0.
        let r = centred(rect(100, 48, 2020, 1128));
        assert_eq!(r, Rect { x: 100 + 959 - 815, y: 48 + 539 - 458, w: 1632, h: 918 });
    }
}
