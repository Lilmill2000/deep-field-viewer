//! The hand-off to the Python tools (PHASE3_DESIGN §13, SPEED_PLAN 3.5) and
//! the fallback for files the engine cannot read (§14).
//!
//! - Crop / export (C) and Save as (Ctrl+S): the picture's section (§13.2,
//!   `section.rs`; P4-6: made now, a copy of the picture and its levels,
//!   `App::handoff_section`) gets the hand-off JSON, and `pythonw dfv_attach.py
//!   --attach <section>` is started. On its ready event the native window
//!   hides; when the child exits, the window comes back at the Python
//!   window's last rectangle and takes its reply (the path shown, the status
//!   text).
//! - A file the engine refuses with `needs_fallback`: `pythonw dfv_attach.py
//!   --open <path> --place L,T,W,H,MAX,DPI --ready <event>`; on the ready
//!   event the native window closes (the Python window is now the viewer).
//!
//! A thread per child (`dfv-handoff`) waits on the ready event and the
//! process, and posts the window `msg` with wParam `seq << 2 | kind`
//! (`READY` or `EXITED`, lParam the exit code).

use std::path::{Path, PathBuf};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Threading::{
    CreateEventW, CreateProcessW, GetExitCodeProcess, WaitForMultipleObjects, WaitForSingleObject, CREATE_NO_WINDOW,
    INFINITE, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, PostMessageW};

use crate::json::{float, opt_str, str as js, Obj};

pub const READY: usize = 1;
pub const EXITED: usize = 2;

/// What a child is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The crop tool (`crop`) or Save as (`save_as`) on the picture on screen.
    Attach { tool: &'static str },
    /// A file the engine cannot read, opened in the Python app: its name and
    /// the engine's words for the refusal (the box if the child fails).
    Fallback { path: PathBuf, name: String, reason: String },
}

/// A running child.
pub struct Child {
    pub kind: Kind,
    pub seq: u64,
    pub pid: u32,
    pub ready: bool,
    /// The section handed over (kept mapped until the child has exited).
    pub section: Option<std::sync::Arc<super::section::Section>>,
    pub ready_event: String,
}

/// The command prefix that starts the tools, and the folder to start it in:
/// `DFV_TOOLS_CMD` (tests; the full prefix), else the first folder at most
/// four up from the exe's that has `dfv_attach.py` and
/// `.venv\Scripts\pythonw.exe` (the development layout, §13.4).
pub fn find_tools() -> Option<(String, Option<PathBuf>)> {
    if let Some(cmd) = std::env::var_os("DFV_TOOLS_CMD").filter(|c| !c.is_empty()) {
        return Some((cmd.to_string_lossy().into_owned(), None));
    }
    let exe = std::env::current_exe().ok()?;
    let mut dir = exe.parent();
    for _ in 0..5 {
        let d = dir?;
        let script = d.join("dfv_attach.py");
        let pythonw = d.join(".venv").join("Scripts").join("pythonw.exe");
        if script.is_file() && pythonw.is_file() {
            let prefix = format!("{} {}", quote(&pythonw.to_string_lossy()), quote(&script.to_string_lossy()));
            return Some((prefix, Some(d.to_path_buf())));
        }
        dir = d.parent();
    }
    None
}

/// One argument quoted for `CommandLineToArgvW` (and Python's own parser).
pub fn quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\u{b}', '"']) {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            c => {
                out.extend(std::iter::repeat_n('\\', slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', slashes * 2));
    out.push('"');
    out
}

/// Standard base64 (for the ICC profile in the JSON).
pub fn base64(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(A[(n >> 18) as usize & 63] as char);
        out.push(A[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { A[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { A[n as usize & 63] as char } else { '=' });
    }
    out
}

/// The native window's place for the JSON: its frame rectangle in physical
/// pixels, maximised, full screen, and its DPI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub rect: RECT,
    pub maximized: bool,
    pub full_screen: bool,
    pub dpi: u32,
}

fn window_json(p: &Place) -> String {
    let mut o = Obj::new();
    o.put("left", p.rect.left.to_string())
        .put("top", p.rect.top.to_string())
        .put("width", (p.rect.right - p.rect.left).to_string())
        .put("height", (p.rect.bottom - p.rect.top).to_string())
        .put("maximized", p.maximized.to_string())
        .put("full_screen", p.full_screen.to_string())
        .put("dpi", p.dpi.to_string());
    o.line()
}

/// What the hand-off JSON says of the picture (§13.2).
pub struct Facts<'a> {
    pub header: &'a dfv_engine::Header,
    pub warning: Option<String>,
    pub band_h: u32,
    pub load_seconds: Option<f64>,
    pub zoom: f64,
    pub cx: f64,
    pub cy: f64,
    pub fitted: bool,
}

/// The hand-off JSON (§13.2).
pub fn attach_json(f: &Facts, place: &Place, tool: &str, ready_event: &str) -> String {
    let h = f.header;
    let mut view = Obj::new();
    view.put("zoom", float(Some(f.zoom)))
        .put("cx", float(Some(f.cx)))
        .put("cy", float(Some(f.cy)))
        .put("fitted", f.fitted.to_string());
    let mut o = Obj::new();
    o.put("path", js(&h.path.to_string_lossy()))
        .put("width", h.width.to_string())
        .put("height", h.height.to_string())
        .put("icc", h.icc.as_ref().map_or_else(|| "null".into(), |i| js(&base64(i))))
        .put("ppi", float(h.ppi))
        .put("bits", h.bits.to_string())
        .put("grey", h.grey.to_string())
        .put("how", js(&h.how))
        .put("warning", opt_str(f.warning.as_deref()))
        .put("band_h", f.band_h.to_string())
        .put("deepest", h.deepest.to_string())
        .put("load_seconds", float(f.load_seconds))
        .put("view", view.line())
        .put("window", window_json(place))
        .put("tool", js(tool))
        .put("ready_event", js(ready_event))
        .put("native_pid", std::process::id().to_string());
    o.line()
}

/// `--place L,T,W,H,MAX,DPI` of the fallback.
pub fn place_arg(p: &Place) -> String {
    format!(
        "{},{},{},{},{},{}",
        p.rect.left,
        p.rect.top,
        p.rect.right - p.rect.left,
        p.rect.bottom - p.rect.top,
        p.maximized as u8,
        p.dpi
    )
}

/// The child's reply (§13.2; one flat object: `path`, `status`, `left`,
/// `top`, `width`, `height`, `maximized`, `full_screen`).
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    pub path: Option<String>,
    pub status: String,
    pub rect: Option<RECT>,
    pub maximized: bool,
    pub full_screen: bool,
}

pub fn parse_reply(text: &str) -> Option<Reply> {
    use super::testctl::{parse, Value};
    let fields = parse(text.trim()).ok()?;
    let get = |k: &str| fields.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let s = |k: &str| match get(k) {
        Some(Value::Str(s)) => Some(s),
        _ => None,
    };
    let n = |k: &str| match get(k) {
        Some(Value::Num(n)) if n.is_finite() && n.abs() < 1e7 => Some(n as i32),
        _ => None,
    };
    let b = |k: &str| matches!(get(k), Some(Value::Bool(true)));
    let rect = match (n("left"), n("top"), n("width"), n("height")) {
        (Some(l), Some(t), Some(w), Some(h)) if w > 0 && h > 0 => Some(RECT { left: l, top: t, right: l + w, bottom: t + h }),
        _ => None,
    };
    Some(Reply { path: s("path"), status: s("status").unwrap_or_default(), rect, maximized: b("maximized"), full_screen: b("full_screen") })
}

/// The box when the child exits without signalling ready.
pub fn failed_box(code: Option<u32>) -> String {
    match code {
        Some(c) => format!("{}\n(The tools ended with exit code {c}.)", super::words::TOOLS_FAILED),
        None => super::words::TOOLS_FAILED.to_string(),
    }
}

/// Start `prefix args` with a new named ready event, and the thread that
/// tells `hwnd` (`msg`) when the child is ready and when it has exited.
/// The child's process id, or the Windows error that stopped it.
pub fn start(hwnd: HWND, msg: u32, seq: u64, prefix: &str, cwd: Option<&Path>, args: &str, ready_name: &str) -> Result<u32, u32> {
    let rn: Vec<u16> = ready_name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: a NUL-terminated name; manual reset, not signalled.
    let ready = unsafe { CreateEventW(None, true, false, PCWSTR(rn.as_ptr())) }.map_err(|e| e.code().0 as u32)?;
    let mut line: Vec<u16> = format!("{prefix} {args}").encode_utf16().chain(Some(0)).collect();
    let dir: Option<Vec<u16>> = cwd.map(|d| d.as_os_str().to_string_lossy().encode_utf16().chain(Some(0)).collect());
    let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: a mutable NUL-terminated command line, structures to fill.
    let made = unsafe {
        CreateProcessW(
            PCWSTR::null(),
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW,
            None,
            dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
            &si,
            &mut pi,
        )
    };
    if let Err(e) = made {
        // SAFETY: the event made above.
        unsafe {
            let _ = CloseHandle(ready);
        }
        return Err(e.code().0 as u32);
    }
    // SAFETY: the thread handle is not needed.
    unsafe {
        let _ = CloseHandle(pi.hThread);
        // Its window may come to the front (it was started by the foreground window).
        let _ = AllowSetForegroundWindow(pi.dwProcessId);
    }
    let (h, process, ev) = (hwnd.0 as isize, pi.hProcess.0 as isize, ready.0 as isize);
    let spawned = std::thread::Builder::new()
        .name("dfv-handoff".into())
        .spawn(move || watch(h, msg, seq, HANDLE(process as *mut _), HANDLE(ev as *mut _)));
    if spawned.is_ok() {
        super::steps::spawned();
    }
    if spawned.is_err() {
        // No watcher: nothing would ever say it ended. (The child runs on by itself.)
        // SAFETY: our handles.
        unsafe {
            let _ = CloseHandle(HANDLE(process as *mut _));
            let _ = CloseHandle(HANDLE(ev as *mut _));
        }
        return Err(0);
    }
    Ok(pi.dwProcessId)
}

fn tell(hwnd: isize, msg: u32, seq: u64, kind: usize, code: u32) {
    // SAFETY: posting to a window handle; a stale one is refused by Windows.
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM((seq as usize) << 2 | kind), LPARAM(code as isize));
    }
}

fn watch(hwnd: isize, msg: u32, seq: u64, process: HANDLE, ready: HANDLE) {
    // The ready event first: when both are signalled, ready is seen.
    // SAFETY: our two handles, alive until closed below.
    let first = unsafe { WaitForMultipleObjects(&[ready, process], false, INFINITE) };
    let was_ready = first == WAIT_OBJECT_0 || unsafe { WaitForSingleObject(ready, 0) } == WAIT_OBJECT_0;
    if was_ready {
        tell(hwnd, msg, seq, READY, 0);
        // SAFETY: as above.
        unsafe { WaitForSingleObject(process, INFINITE) };
    }
    let mut code = 0u32;
    // SAFETY: the process handle; it has exited.
    unsafe {
        let _ = GetExitCodeProcess(process, &mut code);
    }
    tell(hwnd, msg, seq, EXITED, code);
    // SAFETY: our handles, not used after this.
    unsafe {
        let _ = CloseHandle(process);
        let _ = CloseHandle(ready);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_refusals_go_to_python() {
        use dfv_engine::{messages, Error, ErrorKind};
        // (Said here, not with the engine's own method, which P5-9 takes away.)
        let left = |e: Error| Error { needs_fallback: true, ..e };
        assert!(goes_to_python(&left(Error::unreadable("This JPEG layout isn't read here yet.", Vec::<String>::new()))));
        assert!(goes_to_python(&left(Error::new(ErrorKind::TooBig, "too big"))));
        assert!(!goes_to_python(&Error::unreadable("x", Vec::<String>::new())));
        assert!(!goes_to_python(&left(Error::unreadable(messages::NOT_A_PICTURE, Vec::<String>::new()))));
        assert!(!goes_to_python(&left(Error::damaged("This PNG file is damaged."))));
        assert!(!goes_to_python(&left(Error::new(ErrorKind::FileNotFound, messages::GONE))));
        // A kind this version drops is said so here (PHASE5_DESIGN 4.10, P5-8).
        for k in dfv_engine::Kind::ALL.into_iter().filter(|k| k.dropped()) {
            assert!(!goes_to_python(&dfv_engine::rare::dropped_kind(k)), "{k:?}");
        }
    }

    #[test]
    fn quoting_round_trips_through_the_windows_rules() {
        assert_eq!(quote("plain"), "plain");
        assert_eq!(quote(r"C:\a b\c.jpg"), r#""C:\a b\c.jpg""#);
        assert_eq!(quote(r"C:\dir with space\"), r#""C:\dir with space\\""#);
        assert_eq!(quote(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quote(""), r#""""#);
    }

    #[test]
    fn base64_matches_python() {
        // base64.b64encode(...) in the .venv Python.
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(&[0, 255, 128, 7]), "AP+ABw==");
    }

    #[test]
    fn reply_is_read() {
        let r = parse_reply(
            r#"{"path": "C:\\p\\a.jpg", "status": "Saved a.png  \u00b7  1 MB", "left": -8, "top": 10, "width": 900, "height": 700, "maximized": false, "full_screen": false}"#,
        )
        .unwrap();
        assert_eq!(r.path.as_deref(), Some(r"C:\p\a.jpg"));
        assert_eq!(r.status, "Saved a.png  \u{b7}  1 MB");
        assert_eq!(r.rect, Some(RECT { left: -8, top: 10, right: 892, bottom: 710 }));
        assert!(!r.maximized && !r.full_screen);
        assert!(parse_reply("not json").is_none());
        assert_eq!(parse_reply("{}").unwrap().rect, None);
    }

    #[test]
    fn place_and_json() {
        let p = Place { rect: RECT { left: 10, top: 20, right: 930, bottom: 790 }, maximized: true, full_screen: false, dpi: 144 };
        assert_eq!(place_arg(&p), "10,20,920,770,1,144");
        let mut h = dfv_engine::Header::new(Path::new(r"C:\x\photo.jpg"), dfv_engine::Kind::Jpeg);
        h.width = 30;
        h.height = 20;
        h.icc = Some(vec![1, 2, 3]);
        h.how = "parallel JPEG".into();
        let f = Facts { header: &h, warning: None, band_h: 128, load_seconds: Some(0.5), zoom: 0.25, cx: 15.0, cy: 10.0, fitted: false };
        let j = attach_json(&f, &p, "crop", r"Local\DeepFieldViewer-ready-1-2");
        assert!(j.contains(r#""icc":"AQID""#), "{j}");
        assert!(j.contains(r#""view":{"zoom":0.25,"cx":15.0,"cy":10.0,"fitted":false}"#), "{j}");
        assert!(j.contains(r#""window":{"left":10,"top":20,"width":920,"height":770,"maximized":true,"full_screen":false,"dpi":144}"#), "{j}");
        assert!(j.contains(r#""tool":"crop""#) && j.contains(r#""ready_event":"Local\\DeepFieldViewer-ready-1-2""#), "{j}");
    }
}

// ------------------------------------------------------------------ the window's side

/// Whether a refusal goes to the Python app (§14): the engine says
/// `needs_fallback`, and it is not one of the errors §14 keeps as a box
/// here (missing, locked, other OS errors, damaged, not a picture, out of
/// memory, cancelled). The engine also marks those `needs_fallback` (its
/// Phase 1 meaning: some reader might still try); Python would only show
/// the same box after a window swap.
pub(super) fn goes_to_python(e: &dfv_engine::Error) -> bool {
    use dfv_engine::ErrorKind as K;
    e.needs_fallback
        && !matches!(e.kind, K::FileNotFound | K::Permission | K::Os | K::Damaged | K::Memory | K::Cancelled)
        && e.reason != dfv_engine::messages::NOT_A_PICTURE
}

use super::{words, App};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindowVisible, IsZoomed, SetForegroundWindow, ShowWindow, SetWindowPos, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWMAXIMIZED, SWP_NOZORDER, SWP_SHOWWINDOW, WM_CLOSE};

/// What the window should do with itself, outside the handler (it sends
/// WM_SIZE, which needs the window's state free).
#[derive(Clone, Copy, Debug)]
pub enum Move {
    Hide,
    /// Back from the tools: at `rect` (None: where it was), maximised or not.
    Show { rect: Option<RECT>, maximized: bool },
}

/// Do `m` to `hwnd` (from `after`, no borrow of the window's state held).
pub fn apply(hwnd: HWND, m: Move) {
    // SAFETY: our own window.
    unsafe {
        match m {
            Move::Hide => {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            Move::Show { rect, maximized } => {
                match (rect, maximized) {
                    (_, true) if IsZoomed(hwnd).as_bool() => {
                        let _ = ShowWindow(hwnd, SW_SHOW);
                    }
                    (Some(r), true) => {
                        // Onto the Python window's monitor, then maximised there.
                        let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER);
                        let _ = ShowWindow(hwnd, SW_SHOWMAXIMIZED);
                    }
                    (Some(r), false) => {
                        if IsZoomed(hwnd).as_bool() {
                            let _ = ShowWindow(hwnd, SW_RESTORE);
                        }
                        let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_SHOWWINDOW);
                    }
                    (None, _) => {
                        let _ = ShowWindow(hwnd, SW_SHOW);
                    }
                }
                let _ = SetForegroundWindow(hwnd);
                // The lost-paint fix (§3.4): a repaint after the next composition.
                let h = hwnd.0 as isize;
                if std::thread::Builder::new()
                    .name("repaint".into())
                    .spawn(move || {
                        let _ = super::startup::dwm_flush();
                        super::post(h, super::WM_APP_REPAINT);
                    })
                    .is_ok()
                {
                    super::steps::spawned();
                }
            }
        }
    }
}

impl App {
    /// C or Ctrl+S (after the RAW rule of §12b): the hand-off, now or once
    /// the picture's load and its levels are in. True when the window
    /// should be updated now.
    pub(super) fn request_tool(&mut self, act: words::Act) -> bool {
        if self.handoff.is_some() || !self.after_first_done {
            return false;
        }
        // The tools get every level (P4-6: built now if no view wanted them yet).
        self.want_levels();
        let Some(p) = &self.picture else { return false };
        let crop = act == words::Act::Crop;
        let name = super::base_name(&p.store.header().path);
        let st = p.store.status();
        if self.loaded.is_some() {
            if let Some(e) = st.error() {
                // Nothing to crop or save: the read's own box again (as Python's
                // tools would refuse a picture that failed to read).
                self.tool_wait = None;
                self.queue_box(words::read_failed_box(&name, &dfv_engine::plain_words(&e, dfv_engine::Doing::Read)));
                return false;
            }
        }
        let levels_in = match (&p.levels, p.levels_tried) {
            // (Not wanted: there was no memory for them; the tools get none.)
            (Some(l), _) => l.all_in() || !l.wanted(),
            (None, tried) => tried || p.store.header().deepest == 0,
        };
        let done = st.done();
        self.say(if crop { words::CROP_HANDOFF } else { words::SAVE_AS_HANDOFF }.into());
        if self.loaded.is_none() || !done || !levels_in {
            // The tools get the whole picture: once it is in (load_ended, on_bands).
            self.tool_wait = Some(act);
            self.refresh_chrome(false);
            return true;
        }
        self.tool_wait = None;
        let started = self.start_attach(if crop { "crop" } else { "save_as" });
        self.refresh_chrome(false);
        started || true
    }

    /// A load or a batch of levels has come in: what waited for it (§13.1 step 2).
    pub(super) fn tool_wait_check(&mut self) {
        if let Some(act) = self.tool_wait.take() {
            self.request_tool(act);
        }
    }

    fn place(&self) -> Place {
        let mut r = RECT::default();
        // SAFETY: our own window; a RECT to fill.
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut r);
        }
        // SAFETY: our own window.
        let maximized = unsafe { IsZoomed(self.hwnd) }.as_bool();
        Place { rect: r, maximized, full_screen: self.full.is_some(), dpi: self.dpi() }
    }

    fn next_handoff_seq(&mut self) -> u64 {
        self.handoff_seq += 1;
        self.handoff_seq
    }

    fn tools_failed(&mut self, code: Option<u32>) {
        self.say(words::TOOLS_FAILED.into());
        self.queue_box(failed_box(code));
    }

    /// Write the JSON into the picture's section and start the tools on it.
    fn start_attach(&mut self, tool: &'static str) -> bool {
        let Some((prefix, cwd)) = find_tools() else {
            self.say(words::TOOLS_MISSING.into());
            self.queue_box(words::TOOLS_MISSING.into());
            return false;
        };
        let seq = self.next_handoff_seq();
        let ready_name = format!(r"Local\DeepFieldViewer-ready-{}-{seq}", std::process::id());
        let place = self.place();
        if let Some(h) = self.picture.as_ref().map(|p| p.store.header().clone()).filter(|h| h.top > 0) {
            // A picture held reduced (P4-13) has no level 0 to hand over:
            // the Python app opens the file itself (and holds it reduced as
            // it always has) for the tool, in this window's place.
            let name = h.path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            let e = dfv_engine::Error::too_big(dfv_engine::messages::TOO_BIG_FOR_ROWS);
            let _ = (tool, seq, &ready_name, &place, &prefix, &cwd);
            if self.start_fallback(&h.path, &name, &e) {
                return true;
            }
            self.tools_failed(None);
            return false;
        }
        let Some(section) = self.handoff_section() else {
            // (Windows gave no section for this picture: there is nothing to hand over.)
            self.tools_failed(None);
            return false;
        };
        let Some(p) = &self.picture else { return false };
        let st = p.store.status();
        let facts = Facts {
            header: p.store.header(),
            warning: st.warning(),
            band_h: st.band_h(),
            load_seconds: st.load_seconds(),
            zoom: self.view.zoom,
            cx: self.view.cx,
            cy: self.view.cy,
            fitted: self.view.fitted,
        };
        let json = attach_json(&facts, &place, tool, &ready_name);
        if !section.write_json(&json) {
            self.tools_failed(None);
            return false;
        }
        section.set_state(super::section::HANDED_OFF);
        let args = format!("--attach {}", quote(&section.name));
        match start(self.hwnd, super::WM_APP_HANDOFF, seq, &prefix, cwd.as_deref(), &args, &ready_name) {
            Ok(pid) => {
                self.handoff = Some(Child { kind: Kind::Attach { tool }, seq, pid, ready: false, section: Some(section), ready_event: ready_name });
                self.handoffs_started += 1;
                true
            }
            Err(code) => {
                section.set_state(super::section::LOADED);
                self.let_section_go();
                self.tools_failed(Some(code));
                false
            }
        }
    }

    /// The picture's section for the tools (P4-6, PHASE4_DESIGN 4.2): the
    /// one made already, else made now: level 0 and every level copied in
    /// (the levels built first, here, if they are wanted and not all in).
    /// None: no picture whose load has ended well, or Windows refused the
    /// section.
    pub(super) fn handoff_section(&mut self) -> Option<std::sync::Arc<super::section::Section>> {
        let p = self.picture.as_ref()?;
        if let Some(s) = &p.section {
            return Some(s.clone());
        }
        let st = p.store.status();
        if self.loaded.is_none() || !st.done() || st.error().is_some() || st.cancelled() {
            return None;
        }
        self.want_levels();
        let p = self.picture.as_ref()?;
        let st = p.store.status();
        if let Some(l) = p.levels.as_ref().filter(|l| l.wanted()) {
            // The builder may hold a unit: wait for it (a few ms).
            let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while !l.build_all(&p.frame, st, dfv_engine::worker_count()) && std::time::Instant::now() < end {
                std::thread::yield_now();
            }
        }
        let h = p.store.header();
        // SAFETY: the load has ended: nothing writes the frame.
        let rows = unsafe { p.frame.rows_shared() };
        let levels = p.levels.as_ref().filter(|l| l.all_in());
        let level = |k: u32| levels.and_then(|l| l.rows(k, 0, l.size(k).1));
        let s = super::section::Section::copy_of(h.width, h.height, h.deepest as u32, h.icc.as_ref().map_or(0, |i| i.len()), rows, &level);
        // A picture shown from its file's mapping: the rows just copied
        // leave the working set again (PHASE4_DESIGN 6.1).
        p.frame.release_rows(0, h.height);
        let s = s?;
        self.picture.as_mut()?.section = Some(s.clone());
        Some(s)
    }

    /// The tools are done with the section: the picture lets it go (the
    /// next hand-off makes it again).
    fn let_section_go(&mut self) {
        if let Some(p) = self.picture.as_mut() {
            p.section = None;
        }
    }

    /// A file the engine refuses with `needs_fallback` (see `goes_to_python`): the Python app
    /// opens it, placed where this window is; this window closes once it is
    /// up. False when the tools are not there (the caller shows its box).
    pub(super) fn start_fallback(&mut self, path: &Path, name: &str, e: &dfv_engine::Error) -> bool {
        if self.handoff.is_some() {
            return false;
        }
        let Some((prefix, cwd)) = find_tools() else { return false };
        let seq = self.next_handoff_seq();
        let ready_name = format!(r"Local\DeepFieldViewer-ready-{}-{seq}", std::process::id());
        let place = self.place();
        let args = format!(
            "--open {} --place {} --ready {}",
            quote(&path.to_string_lossy()),
            place_arg(&place),
            quote(&ready_name)
        );
        let reason = e.reason.lines().next().unwrap_or("").to_string();
        match start(self.hwnd, super::WM_APP_HANDOFF, seq, &prefix, cwd.as_deref(), &args, &ready_name) {
            Ok(pid) => {
                let kind = Kind::Fallback { path: path.to_path_buf(), name: name.to_string(), reason };
                self.handoff = Some(Child { kind, seq, pid, ready: false, section: None, ready_event: ready_name });
                self.handoffs_started += 1;
                true
            }
            Err(_) => false,
        }
    }

    /// `WM_APP_HANDOFF`: a child is ready, or has exited. True when the
    /// window should be updated now.
    pub(super) fn on_handoff(&mut self, wp: usize, code: u32) -> bool {
        let (seq, what) = ((wp >> 2) as u64, wp & 3);
        let Some(child) = self.handoff.as_mut().filter(|c| c.seq == seq) else { return false };
        if what == READY {
            child.ready = true;
            match child.kind {
                Kind::Attach { .. } => self.want_move = Some(Move::Hide),
                Kind::Fallback { .. } => {
                    // The Python window is the viewer now (placement saved as on a close).
                    // SAFETY: posting to our own window.
                    unsafe {
                        let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                }
            }
            return false;
        }
        let Some(child) = self.handoff.take() else { return false };
        self.last_child_exit = Some(code);
        match (&child.kind, child.ready) {
            (Kind::Attach { .. }, true) => {
                self.handoffs_returned += 1;
                let reply = child.section.as_ref().and_then(|s| s.reply()).and_then(|t| parse_reply(&t));
                if let Some(s) = &child.section {
                    s.set_state(super::section::LOADED);
                }
                self.let_section_go();
                self.come_back(reply);
            }
            (Kind::Attach { .. }, false) => {
                if let Some(s) = &child.section {
                    s.set_state(super::section::LOADED);
                }
                self.let_section_go();
                self.tools_failed(Some(code));
                // SAFETY: our own window.
                if !unsafe { IsWindowVisible(self.hwnd) }.as_bool() {
                    self.want_move = Some(Move::Show { rect: None, maximized: false });
                }
            }
            (Kind::Fallback { name, reason, .. }, false) => {
                let note = self.loaded_note.clone();
                self.say(if note.is_empty() { words::VIEW_HINT.into() } else { note });
                self.queue_box(words::open_failed_box(name, reason));
            }
            (Kind::Fallback { .. }, true) => {}
        }
        self.refresh_chrome(false);
        true
    }

    /// Back from the tools: the Python window's place, its status text, and
    /// the picture it ended on.
    fn come_back(&mut self, reply: Option<Reply>) {
        let Some(r) = reply else {
            self.want_move = Some(Move::Show { rect: None, maximized: false });
            let note = self.loaded_note.clone();
            self.say(if note.is_empty() { words::VIEW_HINT.into() } else { note });
            return;
        };
        // In full screen the window keeps its own place (§6.8).
        let rect = if self.full.is_some() || r.full_screen { None } else { r.rect };
        self.want_move = Some(Move::Show { rect, maximized: r.maximized && rect.is_some() });
        let here = self.picture.as_ref().map(|p| p.store.header().path.to_string_lossy().to_lowercase());
        match r.path.as_deref() {
            Some(path) if !path.is_empty() && here.as_deref() != Some(&path.to_lowercase()) => {
                self.open_path(PathBuf::from(path), super::Trigger::Open);
                if !r.status.is_empty() {
                    self.say(r.status.clone());
                }
            }
            _ => {
                let note = self.loaded_note.clone();
                self.say(if !r.status.is_empty() { r.status.clone() } else if note.is_empty() { words::VIEW_HINT.into() } else { note });
            }
        }
    }

    /// The test pipe's `handoff`.
    pub(super) fn handoff_json(&self) -> String {
        let mut o = Obj::new();
        let (state, tool, pid, ready, event) = match &self.handoff {
            None => ("idle", None, None, false, None),
            Some(c) => match &c.kind {
                Kind::Attach { tool } => ("attached", Some(*tool), Some(c.pid), c.ready, Some(c.ready_event.as_str())),
                Kind::Fallback { .. } => ("fallback", None, Some(c.pid), c.ready, Some(c.ready_event.as_str())),
            },
        };
        let section = self.handoff.as_ref().and_then(|c| c.section.as_ref()).or(self.picture.as_ref().and_then(|p| p.section.as_ref()));
        // SAFETY: our own window.
        let visible = unsafe { IsWindowVisible(self.hwnd) }.as_bool();
        o.put("state", js(state))
            .put("tool", opt_str(tool))
            .put("child_pid", pid.map_or_else(|| "null".into(), |p| p.to_string()))
            .put("ready", ready.to_string())
            .put("ready_event", opt_str(event))
            .put("section", opt_str(section.map(|s| s.name.as_str())))
            .put("section_state", section.map_or_else(|| "null".into(), |s| s.state().to_string()))
            .put("levels", section.map_or_else(|| "null".into(), |s| s.plan.levels.len().to_string()))
            .put("tool_wait", opt_str(self.tool_wait.map(|a| if a == words::Act::Crop { "crop" } else { "save_as" })))
            .put("started", self.handoffs_started.to_string())
            .put("returned", self.handoffs_returned.to_string())
            .put("last_exit", self.last_child_exit.map_or_else(|| "null".into(), |c| c.to_string()))
            .put("visible", visible.to_string());
        o.line()
    }

    /// The test pipe's `section`: the picture's section and the SHA-1 of its
    /// level 0 (once its load has ended). P4-6: the section is made only
    /// when a hand-off asks for it, and this asks for it as a hand-off
    /// would (`handoff_section`), once the load has ended; `make: false`
    /// only says whether one exists (the no-section check).
    pub(super) fn section_json(&mut self, make: bool) -> String {
        let mut o = Obj::new();
        if make {
            let _ = self.handoff_section();
        }
        let Some(p) = &self.picture else { return "{\"section\":null}".into() };
        let st = p.store.status();
        let sha = (st.done() && self.loaded.is_some()).then(|| {
            // SAFETY: the load has ended: nothing writes the frame.
            let rows = unsafe { p.frame.rows_shared() };
            super::sha1::hex(rows)
        });
        let s = p.section.as_ref();
        let levels: Vec<String> = s.map_or_else(Vec::new, |s| {
            s.plan.levels.iter().map(|l| format!("[{},{},{},{}]", l.offset, l.width, l.height, l.bytes)).collect()
        });
        o.put("section", opt_str(s.map(|s| s.name.as_str())))
            .put("size", s.map_or_else(|| "null".into(), |s| s.size().to_string()))
            .put("state", s.map_or_else(|| "null".into(), |s| s.state().to_string()))
            .put("levels", format!("[{}]", levels.join(",")))
            .put("deepest", p.store.header().deepest.to_string())
            .put("sha1_level0", opt_str(sha.as_deref()));
        o.line()
    }
}
