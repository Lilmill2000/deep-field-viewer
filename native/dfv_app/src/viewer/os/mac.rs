//! macOS around the window: the menu bar, "open with" from Finder, the
//! folders. The window itself is winit's (`winit.rs`); what is here hangs
//! into its application, for which it leaves these places free.
//!
//! What the menus, the Dock and Finder ask comes to one function of the
//! viewer's (`Heard`). Most of the menu needs none: AppKit does "Hide",
//! "Minimize" or "Enter Full Screen" by itself, with the window in front, and
//! "Close" is the same as the window's red button.

use std::ffi::{c_char, CStr, CString, OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::mac_sys::{bytes, class, dictionary, is, selector, send, string, Id, Owned, Pool};
use super::Dirs;

/// The program's name, as macOS writes it in its menus and folders.
const NAME: &str = "Deep Field Viewer";

/// What the viewer is asked for from outside its window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heard {
    /// Files opened from Finder, dropped on the Dock's icon or given to `open -a`;
    /// also those the program was started with that way, before there is a window.
    Files(Vec<PathBuf>),
    /// The menu's "Open…", "Save as…" and "Settings…".
    Open,
    SaveAs,
    Settings,
    /// "Quit", from the menu, from the Dock, or as the Mac is shut down: whether
    /// the program may end now.
    Quit,
    /// This NSWindow goes into the system's full screen (`on`) or out of it, by
    /// whatever hand; `there`: it has arrived.
    Full { window: usize, on: bool, there: bool },
    /// A window has gone into the Dock or come out of it, or the whole program is
    /// hidden or shown again (`is_away`). AppKit says that another window covers one,
    /// but not on every Mac that one is in the Dock. `there`: that has been done.
    Away { there: bool },
}

/// Who hears it, on the main thread; the answer counts for `Quit` alone.
static HEARS: OnceLock<fn(Heard) -> bool> = OnceLock::new();

fn hear(what: Heard) -> bool {
    HEARS.get().is_none_or(|f| f(what))
}

#[link(name = "AppKit", kind = "framework")]
extern "C" {
    static NSWindowWillEnterFullScreenNotification: Id;
    static NSWindowDidEnterFullScreenNotification: Id;
    static NSWindowWillExitFullScreenNotification: Id;
    static NSWindowDidExitFullScreenNotification: Id;
    static NSWindowWillMiniaturizeNotification: Id;
    static NSWindowDidMiniaturizeNotification: Id;
    static NSWindowDidDeminiaturizeNotification: Id;
    static NSApplicationDidHideNotification: Id;
    static NSApplicationDidUnhideNotification: Id;
}

/// What AppKit says of full screen: (its name, into it, it has arrived).
fn full_names() -> [(Id, bool, bool); 4] {
    // SAFETY: AppKit's own strings, which never change.
    unsafe {
        [
            (NSWindowWillEnterFullScreenNotification, true, false),
            (NSWindowDidEnterFullScreenNotification, true, true),
            (NSWindowWillExitFullScreenNotification, false, false),
            (NSWindowDidExitFullScreenNotification, false, true),
        ]
    }
}

#[link(name = "objc")]
extern "C" {
    fn objc_allocateClassPair(parent: Id, name: *const c_char, extra: usize) -> Id;
    fn objc_registerClassPair(class: Id);
    fn class_addMethod(class: Id, selector: Id, code: *const (), types: *const c_char) -> i8;
}

extern "C" fn open_urls(_: Id, _: Id, _app: Id, urls: Id) {
    let mut files = Vec::new();
    // SAFETY: AppKit's array of NSURLs, for the length of this call.
    unsafe {
        for i in 0..send!(urls, c"count"; usize) {
            let url = send!(urls, c"objectAtIndex:", i => usize; Id);
            if is!(url, c"isFileURL") {
                // (Not its `fileSystemRepresentation`: that writes "é" as "e" and an accent, and
                // the folder's list has the name as it is on the disk.)
                let mut path = bytes(send!(send!(url, c"path"; Id), c"UTF8String"; *const c_char));
                // (It has no path when the name isn't UTF-8, as on a disk of another system's.)
                let mut raw = [0u8; libc::PATH_MAX as usize];
                if path.is_empty() && is!(url, c"getFileSystemRepresentation:maxLength:", raw.as_mut_ptr() => *mut u8, raw.len() => usize) {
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

extern "C" fn settings(_: Id, _: Id, _item: Id) {
    hear(Heard::Settings);
}

extern "C" fn should_end(_: Id, _: Id, _app: Id) -> usize {
    // NSTerminateNow or NSTerminateCancel.
    hear(Heard::Quit) as usize
}

extern "C" fn full(_: Id, _: Id, told: Id) {
    // SAFETY: AppKit's notification, for the length of this call, and its names.
    unsafe {
        let (name, window) = (send!(told, c"name"; Id), send!(told, c"object"; Id) as usize);
        let is = full_names().into_iter().find(|f| is!(name, c"isEqualToString:", f.0 => Id));
        if let Some((_, on, there)) = is {
            hear(Heard::Full { window, on, there });
        }
    }
}

extern "C" fn away(_: Id, _: Id, told: Id) {
    // SAFETY: AppKit's notification, for the length of this call, and its name.
    let there = unsafe { !is!(send!(told, c"name"; Id), c"isEqualToString:", NSWindowWillMiniaturizeNotification => Id) };
    hear(Heard::Away { there });
}

extern "C" fn yes(_: Id, _: Id, _app: Id) -> bool {
    true
}

/// Our own object among AppKit's: the application's delegate, and what the
/// menu's own two entries call. It is made once and never goes.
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
            add(c"dfvSettings:", settings as *const (), c"v@:@");
            add(c"dfvFull:", full as *const (), c"v@:@");
            add(c"dfvAway:", away as *const (), c"v@:@");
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
            Entry("Settings\u{2026}", c"dfvSettings:", ",", 0),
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
pub fn start(hears: fn(Heard) -> bool) -> bool {
    let _pool = Pool::new();
    let _ = HEARS.set(hears);
    // SAFETY: AppKit's application, which there is one of; it doesn't hold its
    // delegate, but ours never goes.
    unsafe {
        let app = send!(class(c"NSApplication"), c"sharedApplication"; Id);
        let Some(ours) = ours().filter(|_| !app.is_null()) else { return false };
        send!(app, c"setDelegate:", ours => Id; ());
        // (Else AppKit opens the command line's file a second time, as if from Finder.)
        if let (Some(key), Some(no)) = (string("NSTreatUnknownArgumentsAsOpen"), string("NO")) {
            if let Some(ours) = dictionary(&[(key.id(), no.id())]) {
                send!(send!(class(c"NSUserDefaults"), c"standardUserDefaults"; Id), c"registerDefaults:", ours.id() => Id; ());
            }
        }
        let told = send!(class(c"NSNotificationCenter"), c"defaultCenter"; Id);
        let any = std::ptr::null_mut();
        for (name, ..) in full_names() {
            send!(told, c"addObserver:selector:name:object:", ours => Id, selector(c"dfvFull:") => Id, name => Id, any => Id; ());
        }
        // (GitHub's Intel Mac never comes from "will" to "did".)
        for name in [
            NSWindowWillMiniaturizeNotification,
            NSWindowDidMiniaturizeNotification,
            NSWindowDidDeminiaturizeNotification,
            NSApplicationDidHideNotification,
            NSApplicationDidUnhideNotification,
        ] {
            send!(told, c"addObserver:selector:name:object:", ours => Id, selector(c"dfvAway:") => Id, name => Id, any => Id; ());
        }
        let Some(bar) = menu_bar(ours) else { return false };
        send!(app, c"setMainMenu:", bar.id() => Id; ());
        true
    }
}

/// The NSWindow a view is in; 0: in none.
pub fn window_of(view: std::ptr::NonNull<std::ffi::c_void>) -> usize {
    // SAFETY: winit's view, which lives as long as the window it was asked for.
    unsafe { send!(view.as_ptr(), c"window"; Id) as usize }
}

/// Whether AppKit has this NSWindow in full screen. (It says so from somewhere on its
/// way in to somewhere on its way out.)
pub fn is_full(window: usize) -> bool {
    const FULL: usize = 1 << 14; // NSWindowStyleMaskFullScreen
    // SAFETY: a window that is there.
    unsafe { send!(window as Id, c"styleMask"; usize) & FULL != 0 }
}

/// Whether this NSWindow is in the Dock, or hidden with the whole program.
pub fn is_away(window: usize) -> bool {
    // SAFETY: a window that is there, and AppKit's application.
    unsafe {
        is!(window as Id, c"isMiniaturized") || is!(send!(class(c"NSApplication"), c"sharedApplication"; Id), c"isHidden")
    }
}

/// Have AppKit take this NSWindow into full screen, or out, when its loop goes on.
pub fn toggle_full(window: usize) {
    let nothing = std::ptr::null_mut();
    // SAFETY: a window that is there; the call that waits holds it.
    unsafe {
        send!(window as Id, c"performSelector:withObject:afterDelay:", selector(c"toggleFullScreen:") => Id, nothing => Id, 0.0 => f64; ());
    }
}

/// The name of `path` as the disk has it: macOS takes `é` as one letter and as two for
/// the same name, on most disks capitals and small letters, too. None: there is no such file.
pub fn name_on_disk(path: &Path) -> Option<OsString> {
    #[repr(C, align(8))]
    struct Told([u8; 1280]);
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut told = Told([0; 1280]);
    // SAFETY: numbers only, for which zeros are fine.
    let mut want: libc::attrlist = unsafe { std::mem::zeroed() };
    (want.bitmapcount, want.commonattr) = (libc::ATTR_BIT_MAP_COUNT, libc::ATTR_CMN_NAME);
    let (list, to) = ((&raw mut want).cast(), told.0.as_mut_ptr().cast());
    // SAFETY: a C string, what is asked for, and as many bytes to write as are said.
    // (A link's own name, not that of what it leads to.)
    if unsafe { libc::getattrlist(path.as_ptr(), list, to, told.0.len(), libc::FSOPT_NOFOLLOW) } != 0 {
        return None;
    }
    // How much there is, then where the name lies from here on and how long it is, with its end.
    let at = |i: usize| told.0.get(i..i + 4).and_then(|b| b.try_into().ok()).map(u32::from_ne_bytes);
    let (from, n) = (4 + at(4)? as usize, at(8)? as usize);
    let name = told.0.get(from..from.checked_add(n)?)?;
    let name = name.split(|b| *b == 0).next().filter(|n| !n.is_empty())?;
    Some(OsStr::from_bytes(name).into())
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
