//! Test mode only, on a Mac (`probe.rs`): what needs a hand at the machine. A menu's entry
//! is chosen and a key pressed as AppKit does it for the user: between two of winit's
//! events, never within one.

use std::ffi::c_char;
use std::cell::RefCell;
use std::ptr::null_mut;

use super::super::mac_sys::{bytes, class, is, send, string, Id, Pool};
use super::super::super::env_is;
use super::super::mac_text;
use super::window::{ns_window, wins, Win};
use super::probe::PROBE;

extern "C" {
    static _dispatch_main_q: u8;
    fn dispatch_async_f(queue: *const u8, context: *mut (), work: extern "C" fn(*mut ()));
}

thread_local! {
    /// What was asked and said of full screen, the keys that came, and when.
    static TOLD: RefCell<Vec<(String, f64)>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn told(what: String) {
    if !env_is("DFV_TEST", "1") {
        return;
    }
    TOLD.with_borrow_mut(|t| {
        if t.len() < 200 {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
            t.push((what, now.map_or(0.0, |t| t.as_secs_f64())));
        }
    });
}

/// The end, all put away: `TOLD` goes where the test wants it (what a slow close waits for).
pub(super) fn last_words() {
    if let Some(to) = std::env::var_os("DFV_TEST_CLOSING").filter(|_| env_is("DFV_TEST", "1")) {
        told("put away".into());
        let _ = std::fs::write(to, all_told());
    }
}

fn all_told() -> String {
    let all: Vec<String> = TOLD.with_borrow(|t| t.iter().map(|(what, at)| format!("[{},{at:.4}]", crate::json::str(what))).collect());
    format!("[{}]", all.join(","))
}

/// Have the main thread do `f` when its loop goes on.
fn soon(f: impl FnOnce() + 'static) {
    extern "C" fn now(f: *mut ()) {
        let _pool = Pool::new();
        // SAFETY: from below, once.
        unsafe { Box::from_raw(f.cast::<Box<dyn FnOnce()>>())() }
    }
    let f: Box<Box<dyn FnOnce()>> = Box::new(Box::new(f));
    // SAFETY: the system's queue of the main thread, which this is; `now` frees what it gets.
    unsafe { dispatch_async_f(&raw const _dispatch_main_q, Box::into_raw(f).cast(), now) }
}

/// `text`, `(a, b)`: what the request has beside `do`.
pub(super) fn ask(win: Win, what: &str, text: &str, (a, b): (i32, i32)) -> Option<String> {
    let _pool = Pool::new();
    match what {
        // The menu bar's entry of that name. False: there is none, or it is grey.
        "choose" => Some(choose(text).to_string()),
        // The menu bar as it is now: "a menu/its entry", a grey one in brackets.
        "menus" => {
            let mut all = Vec::new();
            entries(|menu, entry, on| all.push(crate::json::str(&if on { format!("{menu}/{entry}") } else { format!("({menu}/{entry})") })));
            Some(format!("[{}]", all.join(",")))
        }
        // The key with the number `a`, which types `text`, with `b` (NSEventModifierFlags >> 16)
        // held, into the window that has the keyboard.
        "press" => Some(press(ns_window(win)?, text, a as u16, (b as usize) << 16).to_string()),
        // How the system has its window.
        "how" => {
            let window = ns_window(win)? as Id;
            // SAFETY: a window that is there.
            let (small, seen, key) = unsafe {
                let small = is!(window, c"isMiniaturized");
                (small, send!(window, c"occlusionState"; usize) & 2 != 0, is!(window, c"isKeyWindow"))
            };
            Some(format!("{{\"minimised\":{small},\"seen\":{seen},\"key\":{key},\"full\":{},\"told\":{}}}", super::super::mac::is_full(window as usize), all_told()))
        }
        // Whether the sheet over the window is the system's file panel.
        "panel" => {
            let window = ns_window(win)?;
            // SAFETY: as below.
            Some(unsafe { is!(send!(window as Id, c"attachedSheet"; Id), c"isKindOfClass:", class(c"NSSavePanel") => Id) }.to_string())
        }
        // Where it is on the screen, from the top left, with its title bar; and the bar's height.
        "place" | "second's place" => {
            let w = super::window::window(if what == "place" { win } else { PROBE.with_borrow(|p| *p)? })?;
            let (at, all, inside) = (w.outer_position().ok()?, w.outer_size(), w.surface_size());
            Some(format!("[{},{},{},{},{}]", at.x, at.y, all.width, all.height, all.height - inside.height))
        }
        // The button that cancels in the file panel over the window.
        "refuse" => {
            let window = ns_window(win)?;
            soon(move || {
                // SAFETY: the window is there as long as its panel; an NSSavePanel has `cancel:`. (Not `ok:`, since macOS 26.)
                unsafe {
                    let sheet = send!(window as Id, c"attachedSheet"; Id);
                    if is!(sheet, c"isKindOfClass:", class(c"NSSavePanel") => Id) {
                        send!(sheet, c"cancel:", null_mut() => Id; ());
                    }
                }
            });
            Some("true".into())
        }
        // The numbers of its window, of the second one and of a sheet's (for `screencapture`),
        // whether the program is in front, and `mac_text::firsts`.
        _ => {
            let number = |w: Option<usize>| w.map_or(0, |w| unsafe { send!(w as Id, c"windowNumber"; isize) });
            let first = ns_window(win);
            let second = PROBE.with_borrow(|p| *p).or(wins().get(1).copied()).and_then(ns_window);
            // SAFETY: windows that are there, and AppKit's application.
            let (sheet, front) = unsafe {
                let sheet = first.map(|w| send!(w as Id, c"attachedSheet"; Id) as usize).filter(|s| *s != 0);
                (sheet, is!(send!(class(c"NSApplication"), c"sharedApplication"; Id), c"isActive"))
            };
            let [asked, had, drawn, shown] = mac_text::firsts();
            Some(format!("[{},{},{},{front},{asked:.6},{had:.6},{drawn:.6},{shown:.6}]", number(first), number(second), number(sheet)))
        }
    }
}

/// Every entry that is to be seen: its menu's words, its own, and whether it isn't grey.
/// What `f` gives of the first that it takes.
fn find<T>(mut f: impl FnMut(&str, &str, bool, Id) -> Option<T>) -> Option<T> {
    // SAFETY: the menu bar and what is in it, on the main thread.
    unsafe {
        let words = |of: Id| String::from_utf8_lossy(bytes(send!(send!(of, c"title"; Id), c"UTF8String"; *const c_char))).into_owned();
        let bar = send!(send!(class(c"NSApplication"), c"sharedApplication"; Id), c"mainMenu"; Id);
        for i in 0..send!(bar, c"numberOfItems"; isize) {
            let menu = send!(send!(bar, c"itemAtIndex:", i => isize; Id), c"submenu"; Id);
            send!(menu, c"update"; ());
            for k in 0..send!(menu, c"numberOfItems"; isize) {
                let entry = send!(menu, c"itemAtIndex:", k => isize; Id);
                if is!(entry, c"isSeparatorItem") || is!(entry, c"isHidden") {
                    continue;
                }
                if let Some(t) = f(&words(menu), &words(entry), is!(entry, c"isEnabled"), entry) {
                    return Some(t);
                }
            }
        }
    }
    None
}

fn entries(mut f: impl FnMut(&str, &str, bool)) {
    find(|menu, entry, on, _| {
        f(menu, entry, on);
        None::<()>
    });
}

fn choose(words: &str) -> bool {
    let entry = find(|_, entry, on, id| (on && entry == words).then_some(id as usize));
    if let Some(entry) = entry {
        soon(move || {
            told("chosen".into());
            // SAFETY: an entry of the menu bar, which never goes.
            unsafe {
                let menu = send!(entry as Id, c"menu"; Id);
                let at = send!(menu, c"indexOfItem:", entry as Id => Id; isize);
                send!(menu, c"performActionForItemAtIndex:", at => isize; ());
            }
        });
    }
    entry.is_some()
}

fn press(first: usize, text: &str, code: u16, held: usize) -> bool {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point(f64, f64);
    const DOWN: usize = 10; // NSEventTypeKeyDown
    let text = text.to_string();
    soon(move || {
        // SAFETY: AppKit's own, on the main thread; the strings live until the event is made.
        unsafe {
            let app = send!(class(c"NSApplication"), c"sharedApplication"; Id);
            // (On the way into full screen and out none has it.)
            let mut window = send!(app, c"keyWindow"; Id);
            if window.is_null() {
                window = first as Id;
            }
            let Some(typed) = string(&text) else { return };
            for down in [DOWN, DOWN + 1] {
                let event = send!(class(c"NSEvent"), c"keyEventWithType:location:modifierFlags:timestamp:windowNumber:context:characters:charactersIgnoringModifiers:isARepeat:keyCode:",
                    down => usize, Point(0.0, 0.0) => Point, held => usize, 0.0 => f64, send!(window, c"windowNumber"; isize) => isize, null_mut() => Id,
                    typed.id() => Id, typed.id() => Id, false => bool, code => u16; Id);
                send!(app, c"postEvent:atStart:", event => Id, false => bool; ());
            }
        }
    });
    true
}
