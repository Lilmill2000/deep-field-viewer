//! The parts as AccessKit takes them, and as a screen reader gets them: from a window
//! of another process that is made and never shown, through UI Automation.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

use windows::core::{implement, Interface, Ref, BSTR, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, IsWindowVisible, PeekMessageW, RegisterClassExW, SendMessageW, MSG,
    PM_REMOVE, WINDOW_EX_STYLE, WM_GETOBJECT, WNDCLASSEXW, WS_POPUP,
};

use super::super::win::{wide, ASKED};
use super::*;
use crate::viewer::app_events;
use crate::viewer::app_start::{pictures, Viewer};
use crate::viewer::lazy::OLE32;
use crate::viewer::os::{Key as Press, Mods};
use crate::viewer::ui::access::tests::check;
use crate::viewer::ui::access::{FRAME, PANEL, PICTURE};
use crate::viewer::ui::style::{self, Wants};

/// Each part is one node with the role, the name, the value and the state it has.
#[test]
fn a_part_as_accesskit_has_it() {
    let place = crate::viewer::render::Rect { x: 3, y: 4, w: 50, h: 20 };
    let mut parts = Parts { of: 2, ..Parts::default() };
    let kinds = [
        (Kind::Bar, Role::Toolbar),
        (Kind::Words, Role::Label),
        (Kind::News, Role::Label),
        (Kind::Picture, Role::Image),
        (Kind::Button, Role::Button),
        (Kind::Tick, Role::CheckBox),
        (Kind::Radio, Role::RadioButton),
        (Kind::List, Role::ComboBox),
        (Kind::TypedList, Role::EditableComboBox),
        (Kind::Field, Role::TextInput),
        (Kind::Number, Role::SpinButton),
        (Kind::Slider, Role::Slider),
        (Kind::Progress, Role::ProgressIndicator),
    ];
    for (i, (kind, _)) in kinds.iter().enumerate() {
        let p = parts.add(i as u16, *kind, &format!("part {i}"), place);
        p.on = matches!(kind, Kind::Tick | Kind::Radio).then_some(true);
        p.value = if matches!(kind, Kind::Field | Kind::Number) { "7".into() } else { String::new() };
        p.number = (*kind == Kind::Number).then_some([7.0, 1.0, 9.0, 1.0]);
        p.enabled = *kind != Kind::Slider;
        p.keyboard = *kind == Kind::Field;
        parts.inside = Some(Key { of: 2, id: 0, item: 0 });
    }
    parts.focus = Some(Key { of: 2, id: 9, item: 0 });
    let u = update(&parts);
    assert_eq!(u.nodes.len(), kinds.len() + 1);
    assert_eq!((u.nodes[0].0, u.nodes[0].1.children().len(), u.nodes[1].1.children().len()), (WINDOW, 1, kinds.len() - 1));
    for (i, (kind, role)) in kinds.iter().enumerate() {
        let (id, n) = &u.nodes[i + 1];
        assert_eq!(Key::of_number(id.0), Some(Key { of: 2, id: i as u16, item: 0 }));
        assert_eq!(n.role(), *role);
        let name = if matches!(kind, Kind::Words | Kind::News) { n.value() } else { n.label() };
        assert_eq!(name, Some(&format!("part {i}")[..]));
        assert_eq!((n.is_disabled(), n.supports_action(Action::Focus)), (*kind == Kind::Slider, *kind == Kind::Field));
        assert_eq!(n.bounds(), Some(Rect { x0: 3.0, y0: 4.0, x1: 53.0, y1: 24.0 }));
        assert_eq!(n.toggled(), matches!(kind, Kind::Tick | Kind::Radio).then_some(Toggled::True));
    }
    assert_eq!((u.nodes[11].1.numeric_value(), u.nodes[11].1.value()), (Some(7.0), Some("7")));
    assert_eq!(u.focus, u.nodes[10].0);
    // Who has the keyboard but isn't told is the window.
    parts.focus = Some(PICTURE);
    assert_eq!(update(&parts).focus, WINDOW);
}

/// A window that has been busy when a reader asked first: it has the list as soon as
/// the window is free, though nothing in it changes.
#[test]
fn a_busy_window_is_told_later() {
    // (No window has this number: the adapter only keeps it.)
    let window = 0x7FFF_FF01;
    let mut parts = Parts::default();
    parts.add(1, Kind::Button, "Close", crate::viewer::render::Rect { x: 3, y: 4, w: 50, h: 20 });
    let ask = |parts: Option<&Parts>| get_object(window, 0, ROOT_OBJECT as isize, false, || parts.cloned());
    let state = || with(window, |t| (format!("{:?}", t.adapter).contains("Active("), t.told.is_some())).unwrap();
    ask(None);
    assert_eq!(state(), (false, false));
    ask(Some(&parts));
    assert_eq!(state(), (false, false), "the adapter takes no list now, so none is told");
    tell(window, || None);
    assert_eq!(state(), (false, false));
    tell(window, || Some(parts.clone()));
    assert_eq!(state(), (true, true));
    ask(Some(&parts));
    assert_eq!(state(), (true, true));
    gone(window);
    // Free at once: told with the answer.
    ask(Some(&parts));
    assert_eq!(state(), (true, true));
    gone(window);
}

/// What a reader finds under the pointer in the middle of each control, and that
/// nothing is left out that is scrolled away: by AccessKit's own rules.
#[test]
fn what_is_under_the_pointer() {
    use accesskit_consumer::{common_filter, FilterResult, Tree};
    let holds = |r: crate::viewer::render::Rect, (x, y): (i32, i32)| crate::viewer::arrows::inside(r, x, y);
    let dir = pictures("access-under", &[("1.tif", 1200, 800, [200, 30, 40]), ("2.tif", 300, 200, [200, 30, 40])]);
    for (text, h) in [(1.0, 1000), (1.0, 500), (1.5, 700), (2.25, 1000), (2.25, 500)] {
        style::want(Wants { contrast: None, text });
        crate::viewer::os::null::WANTS.set(Wants { contrast: None, text });
        let v = Viewer::open(Some(dir.join("1.tif")), (1300, h));
        v.until_shown("1.tif");
        // How many controls were found.
        let look = |what: &str| {
            v.win.run(Duration::from_secs(20), || v.win.seen(|s| s.posted.is_empty() && s.invalid.is_empty()));
            let parts = app_events::parts().unwrap();
            check(&parts, what);
            let tree = Tree::new(update(&parts), true);
            let root = tree.state().root();
            let panel = parts.list.iter().find(|p| p.key == PANEL).map(|p| p.place);
            let middle = |p: &Part| (p.place.x + p.place.w / 2, p.place.y + p.place.h / 2);
            let open: Vec<_> = parts.list.iter().filter(|p| p.kind == Kind::Item).map(|p| p.place).collect();
            let mut left_out = Vec::new();
            let mut stack = vec![root];
            let mut there = 0;
            while let Some(n) = stack.pop() {
                there += 1;
                if common_filter(&n) != FilterResult::Include {
                    left_out.push(n.label());
                }
                stack.extend(n.children());
            }
            assert_eq!((there, left_out.len()), (parts.list.len() + 1, 0), "{what}, {text}, {h}: {left_out:?}");
            let bar = parts.list.iter().find(|p| p.name == "Full screen bar").map(|p| p.place);
            let mut found = 0;
            for p in parts.list.iter().filter(|p| !matches!(p.kind, Kind::Bar | Kind::Status | Kind::Panel | Kind::Group | Kind::Words | Kind::News | Kind::Picture)) {
                let at = middle(p);
                // (What is scrolled away, or under the list or the bar, can't be pointed at.)
                let away = p.place.w <= 0 || p.key.of != 0 && !panel.is_some_and(|r| holds(r, at));
                let under = p.kind != Kind::Item && open.iter().any(|r| holds(*r, at));
                if away || under || p.key.of != 0 && bar.is_some_and(|r| holds(r, at)) {
                    continue;
                }
                let node = root.node_at_point(accesskit::Point::new(at.0 as f64, at.1 as f64), &common_filter);
                let key = node.map(|n| n.locate().0).and_then(|id| Key::of_number(id.0));
                assert_eq!(key, Some(p.key), "{what}, {text}, {h}: {p:?}");
                found += 1;
            }
            (found, parts)
        };
        app_events::moved(v.win, 500, h / 2, false, Mods::default());
        let (n, _) = look("the window");
        assert!(n >= 12, "the toolbar's ten and both arrows: {n}");
        app_events::key(v.win, Press::Char('c'), Mods::default(), false);
        let (_, parts) = look("the panel");
        let list = parts.list.iter().find(|p| p.kind == Kind::List && p.name == "Format").unwrap().key;
        app_events::asked(v.win, list, Asked::Open(true));
        let (_, parts) = look("a list open");
        assert!(parts.list.iter().any(|p| p.kind == Kind::Item && p.place.w > 0));
        app_events::asked(v.win, list, Asked::Open(false));
        let last = parts.list.iter().find(|p| p.name == "Show in folder").unwrap().key;
        app_events::asked(v.win, last, Asked::Show);
        look("scrolled down");
        app_events::key(v.win, Press::F11, Mods::default(), false);
        v.app(|a| a.slide_bar(true));
        v.until("the bar", |a| a.bar.down() && !a.bar.sliding());
        look("full screen with the panel");
        app_events::key(v.win, Press::Char('c'), Mods::default(), false);
        let (n, _) = look("full screen");
        assert!(n >= 10, "{n}");
        drop(v);
    }
    style::want(Wants::NOTHING);
    crate::viewer::os::null::WANTS.set(Wants::NOTHING);
    let _ = std::fs::remove_dir_all(dir);
}

// ------------------------------------------------------------------ the window

thread_local! {
    static NULL: std::cell::Cell<crate::viewer::os::Win> = Default::default();
}

/// What `win32::wndproc` does for a reader; the viewer's own window is a null window.
unsafe extern "system" fn serves(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let window = hwnd.0 as isize;
    match msg {
        WM_GETOBJECT => {
            if let Some(answer) = get_object(window, wp.0, lp.0, true, app_events::parts) {
                return LRESULT(answer);
            }
        }
        ASKED => {
            wanted(window).into_iter().for_each(|(key, what)| app_events::asked(NULL.get(), key, what));
            tell(window, app_events::parts);
            return LRESULT(0);
        }
        _ => {}
    }
    // SAFETY: the message as it came.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// A line for each part, as the reader is to have it. (`~` is a line's end in a name.)
fn told() -> Vec<String> {
    let parts = app_events::parts().expect("not busy");
    check(&parts, "the window");
    let line = |p: &Part| {
        let on = p.on.map_or("-", |on| if on { "on" } else { "off" });
        let size = (p.key.item == 0 || p.key.item == FRAME).then_some((p.place.w, p.place.h));
        format!("{:?}|{}|{}|{on}|{}|{size:?}", p.kind, p.name, p.value, p.enabled).replace('\n', "~")
    };
    parts.list.iter().map(line).collect()
}

/// The program that the test below reads: the viewer with a picture and the crop tool
/// open, with the text and the height that `DFV_READ` says. It answers "say" with what a
/// reader is to find, and ends with its input.
#[test]
#[ignore = "started by `a_reader_in_another_process`"]
fn a_window_to_read() {
    let Ok(how) = std::env::var("DFV_READ") else { return };
    let (text, h) = how.split_once(' ').expect("the text's size and the height");
    let (wants, h) = (Wants { contrast: None, text: text.parse().unwrap() }, h.parse().unwrap());
    crate::viewer::os::null::WANTS.set(wants);
    style::want(wants);
    let dir = pictures("access-read", &[("1.tif", 1200, 800, [200, 30, 40])]);
    let v = Viewer::open(Some(dir.join("1.tif")), (1300, h));
    v.until_shown("1.tif");
    NULL.set(v.win);
    app_events::key(v.win, Press::Char('c'), Mods::default(), false);
    let (class, title) = (wide("dfv-read"), wide("1.tif - Deep Field Viewer"));
    let c = WNDCLASSEXW { cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(serves), lpszClassName: PCWSTR(class.as_ptr()), ..Default::default() };
    // SAFETY: a class filled in with names that outlive the calls. The window is never shown.
    let hwnd = unsafe {
        assert!(RegisterClassExW(&c) != 0);
        CreateWindowExW(WINDOW_EX_STYLE(0), PCWSTR(class.as_ptr()), PCWSTR(title.as_ptr()), WS_POPUP, 10, 10, 1300, h, None, None, None, None).unwrap()
    };
    let window = hwnd.0 as isize;
    // Nothing is there before a reader asks, and nothing comes for a program that
    // only asks every window for its client area.
    tell(window, || panic!("nobody has asked"));
    front(window, true);
    assert!(!late::loaded());
    if !reader_runs() {
        // SAFETY: our own window; numbers only.
        unsafe { SendMessageW(hwnd, WM_GETOBJECT, None, Some(LPARAM(CLIENT_OBJECT as isize))) };
        assert!(!late::loaded() && with(window, |_| ()).is_none());
    }
    let (say, hear) = channel();
    std::thread::spawn(move || std::io::stdin().lock().lines().map_while(Result::ok).try_for_each(|l| say.send(l)));
    println!("window {window}");
    let end = Instant::now() + Duration::from_secs(100);
    while Instant::now() < end {
        let mut m = MSG::default();
        // SAFETY: this thread's messages, into a MSG.
        while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
            // SAFETY: the message as it came.
            unsafe { DispatchMessageW(&m) };
        }
        v.win.run(Duration::from_millis(3), || false);
        tell(window, app_events::parts);
        match hear.try_recv() {
            Ok(what) if what == "say" => println!("{}\nthat is all", told().join("\n")),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            _ => {}
        }
    }
    gone(window);
    // SAFETY: our own window.
    unsafe { DestroyWindow(hwnd) }.unwrap();
    v.end(dir);
}

// ------------------------------------------------------------------ the reader

struct Reader {
    child: Child,
    to: ChildStdin,
    from: Receiver<String>,
    uia: IUIAutomation,
    root: IUIAutomationElement,
}

/// `CoCreateInstance`, as the program has it: found when it is called.
fn automation() -> IUIAutomation {
    type Init = unsafe extern "system" fn(*const std::ffi::c_void, u32) -> HRESULT;
    type Create = unsafe extern "system" fn(*const GUID, *mut std::ffi::c_void, u32, *const GUID, *mut *mut std::ffi::c_void) -> HRESULT;
    let mut out = std::ptr::null_mut();
    // SAFETY: the functions of those names; the class and its interface, and room for
    // the address, which is ours then.
    unsafe {
        let init: Init = std::mem::transmute(OLE32.proc(b"CoInitializeEx\0").unwrap());
        let create: Create = std::mem::transmute(OLE32.proc(b"CoCreateInstance\0").unwrap());
        init(std::ptr::null(), COINIT_MULTITHREADED.0 as u32).unwrap();
        create(&CUIAutomation, std::ptr::null_mut(), CLSCTX_INPROC_SERVER.0, &IUIAutomation::IID, &mut out).unwrap();
        IUIAutomation::from_raw(out)
    }
}

fn says(words: windows::core::Result<BSTR>) -> String {
    String::from_utf16_lossy(&words.unwrap())
}

/// What a node is like, as `told` has it. (One may go while it is looked at.)
fn read(e: &IUIAutomationElement) -> String {
    look(e).unwrap_or_else(|_| "gone".into())
}

fn look(e: &IUIAutomationElement) -> windows::core::Result<String> {
    // SAFETY: an element of the window under test; what can fail is looked at.
    unsafe {
        let kinds = [
            (UIA_ToolBarControlTypeId, "Bar"),
            (UIA_StatusBarControlTypeId, "Status"),
            (UIA_PaneControlTypeId, "Panel"),
            (UIA_GroupControlTypeId, "Group"),
            (UIA_TextControlTypeId, "Words"),
            (UIA_ImageControlTypeId, "Picture"),
            (UIA_ButtonControlTypeId, "Button"),
            (UIA_CheckBoxControlTypeId, "Tick"),
            (UIA_RadioButtonControlTypeId, "Radio"),
            (UIA_ComboBoxControlTypeId, "List"),
            (UIA_ListItemControlTypeId, "Item"),
            (UIA_EditControlTypeId, "Field"),
            (UIA_SpinnerControlTypeId, "Number"),
            (UIA_SliderControlTypeId, "Slider"),
            (UIA_ProgressBarControlTypeId, "Progress"),
        ];
        let kind = e.CurrentControlType()?;
        let kind = kinds.iter().find(|k| k.0 == kind).map_or("?", |k| k.1);
        let (mut value, mut on) = (String::new(), "-");
        let is = |on: bool| if on { "on" } else { "off" };
        if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
            on = is(p.CurrentToggleState()? == ToggleState_On);
        }
        if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
            on = is(p.CurrentIsSelected()?.as_bool());
        }
        if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
            value = says(Ok(p.CurrentValue()?));
        }
        let r = e.CurrentBoundingRectangle()?;
        let size = (kind != "Item").then_some((r.right - r.left, r.bottom - r.top));
        Ok(format!("{kind}|{}|{value}|{on}|{}|{size:?}", says(Ok(e.CurrentName()?)), e.CurrentIsEnabled()?.as_bool()).replace('\n', "~"))
    }
}

impl Reader {
    fn new(text: f64, height: i32) -> Reader {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["a_window_to_read", "--ignored", "--nocapture"])
            .env("DFV_READ", format!("{text} {height}"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (to, out) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        let (say, from) = channel();
        std::thread::spawn(move || BufReader::new(out).lines().map_while(Result::ok).try_for_each(|l| say.send(l)));
        let mut window = None;
        while window.is_none() {
            let line: String = from.recv_timeout(Duration::from_secs(60)).expect("no window");
            // (The harness writes the test's name on the same line.)
            window = line.split_once("window ").and_then(|(_, n)| n.trim().parse::<isize>().ok());
        }
        let hwnd = HWND(window.unwrap() as *mut _);
        // SAFETY: that program's window.
        assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool(), "the user is to see none of it");
        let uia = automation();
        // SAFETY: the same.
        let root = unsafe { uia.ElementFromHandle(hwnd) }.unwrap();
        Reader { child, to, from, uia, root }
    }

    /// What the window says of itself.
    fn told(&mut self) -> Vec<String> {
        writeln!(self.to, "say").unwrap();
        let next = || self.from.recv_timeout(Duration::from_secs(30)).expect("an answer");
        std::iter::from_fn(|| Some(next()).filter(|l| l != "that is all")).collect()
    }

    fn all(&self) -> Vec<IUIAutomationElement> {
        // SAFETY: elements of the window under test.
        unsafe {
            let all = self.root.FindAll(TreeScope_Descendants, &self.uia.RawViewCondition().unwrap()).unwrap();
            (0..all.Length().unwrap()).map(|i| all.GetElement(i).unwrap()).collect()
        }
    }

    fn find(&self, kind: &str, name: &str) -> IUIAutomationElement {
        let begins = format!("{kind}|{name}|");
        let all = self.all();
        all.iter().find(|e| read(e).starts_with(&begins)).unwrap_or_else(|| panic!("no {begins} in {:#?}", all.iter().map(read).collect::<Vec<_>>())).clone()
    }

    /// Until `done`, as what is asked is done on the window's own thread.
    fn until(&self, what: &str, done: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < end, "never came: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The reader finds what the window shows, all of it and no more.
    fn same(&mut self, what: &str) {
        let told: Vec<String> = self.told().into_iter().map(|l| l.replace("TypedList|", "List|").replace("News|", "Words|")).collect();
        let mut read: Vec<String> = self.all().iter().map(read).collect();
        // (UI Automation goes from a node to its children, `Parts` from line to line.)
        let mut sorted = told.clone();
        (sorted.sort(), read.sort());
        assert_eq!(read, sorted, "{what}");
        assert!(told.len() > 40, "{told:#?}");
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Hears of new values and states.
#[implement(IUIAutomationPropertyChangedEventHandler)]
struct Hearer(Sender<(i32, String)>);

impl IUIAutomationPropertyChangedEventHandler_Impl for Hearer_Impl {
    fn HandlePropertyChangedEvent(&self, sender: Ref<IUIAutomationElement>, property: UIA_PROPERTY_ID, _: &VARIANT) -> windows::core::Result<()> {
        // SAFETY: the element the event came with.
        let name = sender.as_ref().and_then(|e| unsafe { e.CurrentName() }.ok());
        let _ = self.0.send((property.0, name.map_or_else(String::new, |n| says(Ok(n)))));
        Ok(())
    }
}

fn pattern<T: Interface>(e: &IUIAutomationElement, id: UIA_PATTERN_ID) -> T {
    // SAFETY: an element, and a pattern's own interface.
    unsafe { e.GetCurrentPatternAs(id) }.unwrap()
}

#[test]
fn a_reader_in_another_process() {
    let mut r = Reader::new(1.0, 1000);
    r.same("at first");
    // SAFETY (all calls below): elements of the window under test, and their patterns.
    unsafe {
        assert_eq!(says(r.root.CurrentName()), "1.tif - Deep Field Viewer");
        // Told as it changes.
        let (say, news) = channel();
        let hearer: IUIAutomationPropertyChangedEventHandler = Hearer(say).into();
        let of = [UIA_ValueValuePropertyId, UIA_ToggleToggleStatePropertyId, UIA_NamePropertyId, UIA_SelectionItemIsSelectedPropertyId];
        r.uia.AddPropertyChangedEventHandlerNativeArray(&r.root, TreeScope_Subtree, None, &hearer, &of).unwrap();
        let hears = |property: UIA_PROPERTY_ID, name: &str| {
            let end = Instant::now() + Duration::from_secs(20);
            loop {
                let got = news.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(|_| panic!("nobody told of {name:?}"));
                if got == (property.0, name.into()) {
                    return;
                }
            }
        };

        // A button of the toolbar: the picture is larger.
        let zoom = r.find("Button", "Zoom in");
        let more = |e: &IUIAutomationElement| says(e.cast::<IUIAutomationElement6>().unwrap().CurrentFullDescription());
        assert_eq!((more(&zoom), more(&r.find("Button", "Open"))), ("+, =".into(), "Open an image (Ctrl+O)".into()));
        let picture = r.find_kind("Picture");
        let before = says(picture.CurrentName());
        assert!(before.starts_with("1.tif, 1,200 \u{d7} 800 pixels, shown at "), "{before}");
        pattern::<IUIAutomationInvokePattern>(&zoom, UIA_InvokePatternId).Invoke().unwrap();
        r.until("a larger picture", || says(picture.CurrentName()) != before);
        r.same("zoomed in");

        // The crop on, a value typed, a number set, a radio and an item chosen.
        let crop = r.find("Tick", "Crop");
        let toggle: IUIAutomationTogglePattern = pattern(&crop, UIA_TogglePatternId);
        toggle.Toggle().unwrap();
        r.until("the crop", || toggle.CurrentToggleState().unwrap() == ToggleState_On);
        hears(UIA_ToggleToggleStatePropertyId, "Crop");
        let print: IUIAutomationSelectionItemPattern = pattern(&r.find("Radio", "Print"), UIA_SelectionItemPatternId);
        print.Select().unwrap();
        r.until("the print", || print.CurrentIsSelected().unwrap().as_bool());
        let width: IUIAutomationValuePattern = pattern(&r.find("Field", "Width"), UIA_ValuePatternId);
        width.SetValue(&BSTR::from("12.5")).unwrap();
        r.until("the width", || says(width.CurrentValue()) == "12.5");
        hears(UIA_ValueValuePropertyId, "Width");
        let quality = r.find("Number", "Quality");
        let number: IUIAutomationRangeValuePattern = pattern(&quality, UIA_RangeValuePatternId);
        assert_eq!((number.CurrentMinimum().unwrap(), number.CurrentMaximum().unwrap()), (1.0, 100.0));
        number.SetValue(61.0).unwrap();
        r.until("the quality", || number.CurrentValue().unwrap() == 61.0);
        assert_eq!(says(pattern::<IUIAutomationValuePattern>(&quality, UIA_ValuePatternId).CurrentValue()), "61");
        // Half an emoji is no text, but nothing to fall over (in a function that Windows
        // calls, a panic ends the program). For a number it is none.
        let typed: IUIAutomationValuePattern = pattern(&quality, UIA_ValuePatternId);
        typed.SetValue(&BSTR::from_wide(&[0x41, 0xD800, 0x42])).unwrap();
        width.SetValue(&BSTR::from_wide(&[0xDC00])).unwrap();
        println!("a text that is none at all: {:?}", width.SetValue(&BSTR::new()));
        r.told();
        assert_eq!(number.CurrentValue().unwrap(), 61.0);
        r.same("with other values");

        let png = dfv_engine::export::formats::save("png").unwrap().label;
        let format = r.find("List", "Format");
        let list: IUIAutomationExpandCollapsePattern = pattern(&format, UIA_ExpandCollapsePatternId);
        list.Expand().unwrap();
        r.until("the list", || list.CurrentExpandCollapseState().unwrap() == ExpandCollapseState_Expanded);
        r.same("with the list open");
        pattern::<IUIAutomationSelectionItemPattern>(&r.find("Item", png), UIA_SelectionItemPatternId).Select().unwrap();
        let value: IUIAutomationValuePattern = pattern(&format, UIA_ValuePatternId);
        r.until("the format", || says(value.CurrentValue()) == png);
        r.until("the list closed", || list.CurrentExpandCollapseState().unwrap() == ExpandCollapseState_Collapsed);

        // The keyboard goes where it is wanted.
        let height = r.find("Field", "Height");
        height.SetFocus().unwrap();
        r.until("the keyboard", || height.CurrentHasKeyboardFocus().unwrap().as_bool());
        r.same("at the end");

        // The tool closes, and all of it is gone.
        let tool: IUIAutomationTogglePattern = pattern(&r.find("Button", "Crop / export"), UIA_TogglePatternId);
        assert_eq!(tool.CurrentToggleState().unwrap(), ToggleState_On);
        tool.Toggle().unwrap();
        r.until("the panel closed", || r.all().iter().all(|e| !read(e).starts_with("Panel|")));
        r.uia.RemoveAllEventHandlers().unwrap();
    }
}

/// With the largest text in a low window most of the panel is scrolled away: a reader
/// finds it all the same, and can use it.
#[test]
fn a_reader_with_large_text() {
    let mut r = Reader::new(2.25, 500);
    r.same("at first");
    let export = r.find("Button", "Export");
    // SAFETY: elements of the window under test, and their patterns.
    unsafe {
        let top = || export.CurrentBoundingRectangle().unwrap().top;
        let before = top();
        assert!(before > 510, "it is below the window: {before}");
        pattern::<IUIAutomationScrollItemPattern>(&export, UIA_ScrollItemPatternId).ScrollIntoView().unwrap();
        r.until("the button in sight", || top() < 510);
    }
    r.same("scrolled down");
}

impl Reader {
    fn find_kind(&self, kind: &str) -> IUIAutomationElement {
        self.all().into_iter().find(|e| read(e).starts_with(&format!("{kind}|"))).expect("one of that kind")
    }
}
