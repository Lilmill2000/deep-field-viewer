//! `%LOCALAPPDATA%\DeepFieldViewer\window.ini` (PHASE3_DESIGN §10.1): the
//! window's place and the viewer's own switches, read before the window is
//! made (one small file read, parsed in place), and written on close
//! (`WM_CLOSE`; never in full screen or under `DFV_TEST_SIZE`) to a `.part`
//! file moved over the old one with `MoveFileExW`. Unknown keys and sections
//! are kept on rewrite. The Python app's registry settings
//! (`HKCU\Software\DeepFieldViewer\Viewer`, §10.2) are never read or written.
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
//! ```

use windows::core::PCWSTR;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{MonitorFromRect, MONITOR_DEFAULTTONULL};
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETWORKAREA, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    WINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED,
};

/// A saved place: `WINDOWPLACEMENT.rcNormalPosition` and its `showCmd`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Saved {
    pub normal: RECT,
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
            _ => {}
        }
    }
    if let (Some(1), [Some(left), Some(top), Some(right), Some(bottom)]) = (version, r) {
        if right > left && bottom > top {
            s.saved = Some(Saved { normal: RECT { left, top, right, bottom }, maximized, dpi });
        }
    }
    s
}

/// The folder of the native viewer's own files: `%LOCALAPPDATA%\DeepFieldViewer`
/// (Python's `DATA_DIR`, deep_field_viewer.py:32).
pub fn data_dir() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?;
    Some(std::path::PathBuf::from(base).join("DeepFieldViewer"))
}

/// Read window.ini (one small read; missing or unreadable: the defaults).
/// A saved rectangle that is on no monitor now is dropped.
pub fn read() -> Settings {
    data_dir().map_or_else(Settings::default, |d| read_in(&d))
}

/// `read` from the folder `dir`.
pub fn read_in(dir: &std::path::Path) -> Settings {
    let path = dir.join("window.ini");
    let Ok(bytes) = std::fs::read(&path) else { return Settings::default() };
    if bytes.len() > 64 * 1024 {
        return Settings::default();
    }
    let mut s = parse(&String::from_utf8_lossy(&bytes));
    s.saved = s.saved.filter(|saved| on_a_monitor(&saved.normal));
    s
}

/// The off-screen guard: whether any monitor now holds part of `r`
/// (`MonitorFromRect(..., MONITOR_DEFAULTTONULL)`). A place saved on a
/// monitor that is gone gives the default placement.
pub fn on_a_monitor(r: &RECT) -> bool {
    // SAFETY: a RECT to read.
    !unsafe { MonitorFromRect(r, MONITOR_DEFAULTTONULL) }.is_invalid()
}

/// What `GetWindowPlacement` says, as saved: the normal rectangle, and
/// maximised when shown so (or minimised from maximised).
pub fn from_placement(wp: &WINDOWPLACEMENT, dpi: u32) -> Saved {
    let cmd = wp.showCmd as i32;
    let maximized = cmd == SW_SHOWMAXIMIZED.0
        || (cmd == SW_SHOWMINIMIZED.0 && wp.flags.0 & WPF_RESTORETOMAXIMIZED.0 != 0);
    Saved { normal: wp.rcNormalPosition, maximized, dpi }
}

/// The keys of `[window]` this file writes (every other key is kept).
const OURS: [&str; 7] = ["version", "left", "top", "right", "bottom", "maximized", "dpi"];

/// The new text of window.ini: `old` with `[window]`'s own keys replaced by
/// `s` (written right after its first `[window]` header, or in a `[window]`
/// section put first when there is none); every other line kept as it was.
pub fn render(old: &str, s: &Saved) -> String {
    let r = s.normal;
    let block = format!(
        "version=1\nleft={}\ntop={}\nright={}\nbottom={}\nmaximized={}\ndpi={}\n",
        r.left, r.top, r.right, r.bottom, s.maximized as u8, s.dpi
    );
    let mut out = String::new();
    let mut in_window = false;
    let mut wrote = false;
    for line in old.trim_start_matches('\u{feff}').lines() {
        let t = line.trim();
        if let Some(name) = t.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_window = name.trim() == "window";
            out.push_str(line);
            out.push('\n');
            if in_window && !wrote {
                out.push_str(&block);
                wrote = true;
            }
            continue;
        }
        if in_window {
            if let Some((key, _)) = t.split_once('=') {
                if OURS.contains(&key.trim()) {
                    continue;
                }
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    if !wrote {
        out.insert_str(0, &format!("[window]\n{block}"));
    }
    out
}

/// Write the place to window.ini: `window.ini.part` first, then moved over
/// the old file. Gives whether it was written; a failure is ignored by the
/// caller (the place is a convenience).
pub fn write(s: &Saved) -> bool {
    data_dir().is_some_and(|d| write_in(&d, s))
}

/// `write` into the folder `dir` (made if missing).
pub fn write_in(dir: &std::path::Path, s: &Saved) -> bool {
    let dir = dir.to_path_buf();
    let path = dir.join("window.ini");
    let part = dir.join("window.ini.part");
    let old = std::fs::read(&path).ok().filter(|b| b.len() <= 64 * 1024).unwrap_or_default();
    let text = render(&String::from_utf8_lossy(&old), s);
    if std::fs::create_dir_all(&dir).is_err() || std::fs::write(&part, text.as_bytes()).is_err() {
        let _ = std::fs::remove_file(&part);
        return false;
    }
    let wide = |p: &std::path::Path| -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        p.as_os_str().encode_wide().chain(Some(0)).collect()
    };
    let (from, to) = (wide(&part), wide(&path));
    // SAFETY: two NUL-terminated paths.
    let moved = unsafe {
        MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)
    }
    .is_ok();
    if !moved {
        let _ = std::fs::remove_file(&part);
    }
    moved
}

/// The first-run client rectangle (`Main.__init__`, deep_field_viewer.py:1365-1369):
/// 85% of the primary monitor's work area each way, centred on it.
pub fn default_client() -> RECT {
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
    centred(area)
}

/// 85% of `area`, centred (Qt: `resize(int(w * 0.85), int(h * 0.85))`, then
/// `move(area.center() - rect().center())`).
pub fn centred(area: RECT) -> RECT {
    let (aw, ah) = (area.right - area.left, area.bottom - area.top);
    let (w, h) = ((aw as f64 * 0.85) as i32, (ah as f64 * 0.85) as i32);
    // QRect::center() of a w-wide rect at x is x + (w - 1) / 2 (integer).
    let left = area.left + (aw - 1) / 2 - (w - 1) / 2;
    let top = area.top + (ah - 1) / 2 - (h - 1) / 2;
    RECT { left, top, right: left + w, bottom: top + h }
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
                saved: Some(Saved { normal: RECT { left: 213, top: 97, right: 1847, bottom: 1042 }, maximized: true, dpi: 144 }),
                fade_on: true,
                prefetch_off: false,
            }
        );
    }

    #[test]
    fn switches_and_spacing() {
        let s = parse("\u{feff}; comment\r\n[view]\r\n fade = OFF \r\nprefetch=off\r\n[other]\r\nfade=windows\r\n");
        assert!(!s.fade_on && s.prefetch_off && s.saved.is_none());
        assert!(parse("[view]\nfade=windows\n").fade_on);
        assert!(parse("[view]\nfade = ON\n").fade_on);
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
        assert!(place("version=1\n", "left=a\ntop=0\nright=800\nbottom=600\n").saved.is_none(), "not a number");
        let s = place("version=1\nmaximized=0\ndpi=5\n", "left=-7\ntop=-7\nright=800\nbottom=600\n").saved.unwrap();
        assert_eq!((s.maximized, s.dpi, s.normal.left), (false, 96, -7));
        assert_eq!(parse(""), Settings::default());
        assert_eq!(parse("garbage\n[[[\n=\n"), Settings::default());
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT { left, top, right, bottom }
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

    #[test]
    fn placement_to_saved() {
        let mut wp = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            showCmd: SW_SHOWMAXIMIZED.0 as u32,
            rcNormalPosition: rect(1, 2, 3, 4),
            ..Default::default()
        };
        assert_eq!(from_placement(&wp, 120), Saved { normal: rect(1, 2, 3, 4), maximized: true, dpi: 120 });
        wp.showCmd = windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL.0 as u32;
        assert!(!from_placement(&wp, 96).maximized);
        // Minimised: maximised only if it goes back to maximised.
        wp.showCmd = SW_SHOWMINIMIZED.0 as u32;
        assert!(!from_placement(&wp, 96).maximized);
        wp.flags = WPF_RESTORETOMAXIMIZED;
        assert!(from_placement(&wp, 96).maximized);
    }

    #[test]
    fn the_off_screen_guard() {
        let area = {
            let mut a = RECT::default();
            unsafe {
                let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some((&mut a as *mut RECT).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
            }
            a
        };
        assert!(on_a_monitor(&centred(area)), "the default place is on a monitor");
        assert!(on_a_monitor(&default_client()));
        assert!(!on_a_monitor(&rect(-60000, -60000, -58800, -59200)), "far off every monitor");
        assert!(!on_a_monitor(&rect(60000, 60000, 61200, 60800)));
        // Partly on a monitor counts as on it (Windows moves it the rest of the way).
        assert!(on_a_monitor(&rect(area.left - 500, area.top + 10, area.left + 50, area.top + 400)));
    }

    #[test]
    fn write_then_read_in_a_scratch_folder() {
        let scratch = std::env::temp_dir().join(format!("dfv-placement-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        let dir = scratch.join("DeepFieldViewer");
        // The folder is made when missing.
        let s = Saved { normal: default_client(), maximized: true, dpi: 96 };
        assert!(write_in(&dir, &s));
        assert_eq!(read_in(&dir).saved, Some(s));
        std::fs::write(dir.join("window.ini"), "[view]\nfade=windows\n[mine]\na=b\n").unwrap();
        assert!(write_in(&dir, &s));
        let back = read_in(&dir);
        let text = std::fs::read_to_string(dir.join("window.ini")).unwrap();
        let part_left = dir.join("window.ini.part").exists();
        // An off-screen place reads back as none (the default placement).
        assert!(write_in(&dir, &Saved { normal: rect(-60000, -60000, -58800, -59200), maximized: false, dpi: 96 }));
        let off = read_in(&dir);
        let _ = std::fs::remove_dir_all(&scratch);
        assert!(!part_left, "the .part file is moved, not left");
        assert_eq!(back.saved, Some(s));
        assert!(back.fade_on);
        assert!(text.ends_with("[mine]\na=b\n"), "{text}");
        assert_eq!(off.saved, None);
        assert!(off.fade_on);
    }

    #[test]
    fn default_is_85_percent_centred() {
        // A 2560 x 1392 work area (taskbar at the bottom).
        let r = centred(RECT { left: 0, top: 0, right: 2560, bottom: 1392 });
        assert_eq!((r.right - r.left, r.bottom - r.top), (2176, 1183));
        assert_eq!((r.left, r.top), (1279 - 1087, 695 - 591));
        // On a work area that does not start at 0.
        let r = centred(RECT { left: 100, top: 48, right: 2020, bottom: 1128 });
        assert_eq!((r.right - r.left, r.bottom - r.top), (1632, 918));
        assert_eq!((r.left, r.top), (100 + 959 - 815, 48 + 539 - 458));
    }
}
