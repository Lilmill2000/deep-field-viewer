//! macOS around the window: the menu bar, "open with" from Finder, the
//! folders. The window itself is winit's (`winit.rs`); what is here hangs
//! into its application, for which it leaves these places free.
//!
//! What the menus, the Dock and Finder ask comes to one function of the
//! viewer's (`Heard`). Most of the menu needs none: AppKit does "Hide",
//! "Minimize" or "Enter Full Screen" by itself, with the window in front, and
//! "Close" is the same as the window's red button.

use std::ffi::{c_char, CStr, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::OnceLock;

use super::mac_sys::{bytes, class, selector, send, string, Id, Owned, Pool};
use super::Dirs;

/// The program's name, as macOS writes it in its menus and folders.
const NAME: &str = "Deep Field Viewer";

/// What the viewer is asked for from outside its window.
#[allow(dead_code)] // (until L3b)
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heard {
    /// Files opened from Finder, dropped on the Dock's icon or given to `open -a`;
    /// also those the program was started with that way, before there is a window.
    Files(Vec<PathBuf>),
    /// The menu's "Open…" and "Save as…".
    Open,
    SaveAs,
    /// "Quit", from the menu, from the Dock, or as the Mac is shut down: whether
    /// the program may end now.
    Quit,
}

/// Who hears it, on the main thread; the answer counts for `Quit` alone.
static HEARS: OnceLock<fn(Heard) -> bool> = OnceLock::new();

fn hear(what: Heard) -> bool {
    HEARS.get().is_none_or(|f| f(what))
}

#[link(name = "objc")]
extern "C" {
    fn objc_allocateClassPair(parent: Id, name: *const c_char, extra: usize) -> Id;
    fn objc_registerClassPair(class: Id);
    fn class_addMethod(class: Id, selector: Id, code: *const (), types: *const c_char) -> bool;
}

extern "C" fn open_urls(_: Id, _: Id, _app: Id, urls: Id) {
    let mut files = Vec::new();
    // SAFETY: AppKit's array of NSURLs, for the length of this call.
    unsafe {
        for i in 0..send!(urls, c"count"; usize) {
            let url = send!(urls, c"objectAtIndex:", i => usize; Id);
            if send!(url, c"isFileURL"; bool) {
                // (Not its `fileSystemRepresentation`: that writes "é" as "e" and an accent, and
                // the folder's list has the name as it is on the disk.)
                let mut path = bytes(send!(send!(url, c"path"; Id), c"UTF8String"; *const c_char));
                // (It has no path when the name isn't UTF-8, as on a disk of another system's.)
                let mut raw = [0u8; libc::PATH_MAX as usize];
                if path.is_empty() && send!(url, c"getFileSystemRepresentation:maxLength:", raw.as_mut_ptr() => *mut u8, raw.len() => usize; bool) {
                    path = bytes(raw.as_ptr().cast());
                }
                if !path.is_empty() {
                    files.push(PathBuf::from(OsStr::from_bytes(path)));
                }
            }
        }
    }
    if !files.is_empty() {
        hear(Heard::Files(files));
    }
}

extern "C" fn open(_: Id, _: Id, _item: Id) {
    hear(Heard::Open);
}

extern "C" fn save_as(_: Id, _: Id, _item: Id) {
    hear(Heard::SaveAs);
}

extern "C" fn should_end(_: Id, _: Id, _app: Id) -> usize {
    // NSTerminateNow or NSTerminateCancel.
    hear(Heard::Quit) as usize
}

extern "C" fn yes(_: Id, _: Id, _app: Id) -> bool {
    true
}

/// Our own object among AppKit's: the application's delegate, and what the
/// menu's own two entries call. It is made once and never goes.
#[allow(dead_code)] // (until L3b)
fn ours() -> Option<Id> {
    static OURS: OnceLock<usize> = OnceLock::new();
    let made = OURS.get_or_init(|| {
        // SAFETY: a new class with a name of its own; each function has the
        // arguments and the answer its types say (the object, the selector and
        // one or two objects; nothing, an unsigned long or a BOOL).
        unsafe {
            let c = objc_allocateClassPair(class(c"NSObject"), c"DFVApplication".as_ptr(), 0);
            if c.is_null() {
                return 0;
            }
            let add = |name: &CStr, code: *const (), types: &CStr| class_addMethod(c, selector(name), code, types.as_ptr());
            add(c"application:openURLs:", open_urls as *const (), c"v@:@@");
            add(c"dfvOpen:", open as *const (), c"v@:@");
            add(c"dfvSaveAs:", save_as as *const (), c"v@:@");
            add(c"applicationShouldTerminate:", should_end as *const (), c"Q@:@");
            let answer = if cfg!(target_arch = "x86_64") { c"c@:@" } else { c"B@:@" };
            add(c"applicationSupportsSecureRestorableState:", yes as *const (), answer);
            objc_registerClassPair(c);
            send!(c, c"new"; Id) as usize
        }
    });
    (*made != 0).then_some(*made as Id)
}

/// One entry: its words, what it does, its key with Command and what else is held.
/// No words: a line.
struct Entry(&'static str, &'static CStr, &'static str, usize);

const LINE: Entry = Entry("", c"", "", 0);
const CONTROL: usize = 1 << 18;
const OPTION: usize = 1 << 19;
const COMMAND: usize = 1 << 20;

/// The menus, `{}` for the program's name. The first is titled by the system.
const MENUS: [(&str, &[Entry]); 4] = [
    (
        "",
        &[
            Entry("About {}", c"orderFrontStandardAboutPanel:", "", 0),
            LINE,
            Entry("Hide {}", c"hide:", "h", 0),
            Entry("Hide Others", c"hideOtherApplications:", "h", OPTION),
            Entry("Show All", c"unhideAllApplications:", "", 0),
            LINE,
            Entry("Quit {}", c"terminate:", "q", 0),
        ],
    ),
    (
        "File",
        &[
            Entry("Open\u{2026}", c"dfvOpen:", "o", 0),
            Entry("Save as\u{2026}", c"dfvSaveAs:", "s", 0),
            LINE,
            Entry("Close", c"performClose:", "w", 0),
        ],
    ),
    // (AppKit makes it "Exit Full Screen" there.)
    ("View", &[Entry("Enter Full Screen", c"toggleFullScreen:", "f", CONTROL)]),
    ("Window", &[Entry("Minimize", c"performMiniaturize:", "m", 0), Entry("Zoom", c"performZoom:", "", 0)]),
];

/// The menu bar (an NSMenu), not shown yet; `target` is asked for our own entries.
#[allow(dead_code)] // (until L3b)
pub(super) fn menu_bar(target: Id) -> Option<Owned> {
    let _pool = Pool::new();
    // SAFETY: AppKit's own classes, and strings that live as long as they are
    // handed over; a menu keeps its entries, an entry its menu.
    unsafe {
        let menu = |title: &str| {
            let m = send!(class(c"NSMenu"), c"alloc"; Id);
            Owned::new(send!(m, c"initWithTitle:", string(title)?.id() => Id; Id))
        };
        let entry = |words: &str, action: Id, key: &str| {
            let (words, key) = (string(words)?, string(key)?);
            let e = send!(class(c"NSMenuItem"), c"alloc"; Id);
            Owned::new(send!(e, c"initWithTitle:action:keyEquivalent:", words.id() => Id, action => Id, key.id() => Id; Id))
        };
        let bar = menu("")?;
        for (title, entries) in MENUS {
            let below = menu(title)?;
            for Entry(words, action, key, held) in entries {
                if words.is_empty() {
                    send!(below.id(), c"addItem:", send!(class(c"NSMenuItem"), c"separatorItem"; Id) => Id; ());
                    continue;
                }
                let e = entry(&words.replace("{}", NAME), selector(action), key)?;
                send!(e.id(), c"setKeyEquivalentModifierMask:", COMMAND | held => usize; ());
                if action.to_bytes().starts_with(b"dfv") {
                    send!(e.id(), c"setTarget:", target => Id; ());
                }
                send!(below.id(), c"addItem:", e.id() => Id; ());
            }
            let top = entry(title, std::ptr::null_mut(), "")?;
            send!(top.id(), c"setSubmenu:", below.id() => Id; ());
            send!(bar.id(), c"addItem:", top.id() => Id; ());
        }
        Some(bar)
    }
}

/// The menu bar, and `hears` for what it, the Dock and Finder ask. Called once,
/// on the main thread, when winit's event loop has been made (not before: its
/// application has to be the first; and without its own menu, which would
/// take this one's place) and before it runs. False: AppKit isn't there.
#[allow(dead_code)] // (until L3b)
pub fn start(hears: fn(Heard) -> bool) -> bool {
    let _pool = Pool::new();
    let _ = HEARS.set(hears);
    // SAFETY: AppKit's application, which there is one of; it doesn't hold its
    // delegate, but ours never goes.
    unsafe {
        let app = send!(class(c"NSApplication"), c"sharedApplication"; Id);
        let Some(ours) = ours().filter(|_| !app.is_null()) else { return false };
        send!(app, c"setDelegate:", ours => Id; ());
        let Some(bar) = menu_bar(ours) else { return false };
        send!(app, c"setMainMenu:", bar.id() => Id; ());
        true
    }
}

/// `~/Library/Application Support`, `~/Library/Caches` (each a folder of ours in
/// it) and the temp folder.
pub fn dirs() -> Option<Dirs> {
    let library = std::env::home_dir().filter(|h| h.is_absolute())?.join("Library");
    Some(Dirs {
        settings: library.join("Application Support").join(NAME),
        cache: library.join("Caches").join(NAME).join("previews"),
        temp: std::env::temp_dir(),
    })
}

/// This thread gives way to every other from now on, on the disk too. (Here one
/// it starts doesn't take that over: `sys/qos.h`.)
pub fn give_way() {
    // SAFETY: this thread's own, no pointers.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
}
