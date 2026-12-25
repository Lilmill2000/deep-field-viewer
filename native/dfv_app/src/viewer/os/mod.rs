//! Everything the viewer asks of the system it runs on (PHASE6_DESIGN 4.1).
//! `cfg` picks the file; the calls are plain functions and `Win` is a plain
//! number, so Windows pays nothing for it. What the window hears is
//! `app_events`, its start and end `app_start` (V1). Drawing, text and what else
//! needs the system in the viewer's other files has its Windows part in blocks
//! marked `cfg(windows)` (V2); words come from `text_linux` and `mac_text`
//! elsewhere. The files of the other systems are filled in one by one, and
//! nothing here changes for that.
//!
//! What every `Win` has to keep: `client` is (0, 0) while the window is
//! minimised or wholly hidden, and `app_events::sized` is called when it is
//! back. By that alone a film knows that it is to rest, and that it is to go on.

use std::path::PathBuf;

mod ask;
#[cfg(test)]
pub mod null;
#[cfg(test)]
mod null_tests;

#[cfg(windows)]
pub mod access_win;
#[cfg(windows)]
#[cfg_attr(test, allow(dead_code))]
mod reveal;
#[cfg(windows)]
#[cfg_attr(test, allow(dead_code))]
pub mod wants;
// (The tests' viewer sits on the null window: of this one they use parts.)
#[cfg(windows)]
#[cfg_attr(test, allow(dead_code))]
pub mod win;

mod pictures;
#[cfg(unix)]
pub mod dialogs;
#[cfg(unix)]
#[cfg_attr(test, allow(dead_code))]
mod shell;
#[cfg(unix)]
mod winit;

#[cfg(target_os = "linux")]
mod access_linux;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
pub mod text_linux;

#[cfg(target_os = "macos")]
mod access_mac;
#[cfg(target_os = "macos")]
pub mod mac;
#[cfg(target_os = "macos")]
pub mod mac_present;
#[cfg(target_os = "macos")]
mod mac_sys;
#[cfg(all(test, target_os = "macos"))]
mod mac_tests;
#[cfg(target_os = "macos")]
pub mod mac_text;

pub use ask::{Answer, Ask, Buttons, Filter};
pub use pictures::pictures;

use super::render::{BackBuffer, Rect};
use super::ui::access::{Asked, Parts};

// The tests have a window that only writes down what it is asked.
#[cfg(test)]
pub use null::{ask, come_first, give_way, loaded_modules, may_go_away, preload, wants, Paint, Win};
#[cfg(test)]
#[allow(unused_imports)] // (until V10)
pub use null::{dirs, open_in_viewer, open_with_default, reveal};

#[cfg(all(windows, not(test)))]
pub use ask::ask;
#[cfg(all(windows, not(test)))]
pub use reveal::{open_in_viewer, open_with_default, reveal};
#[cfg(all(windows, not(test)))]
#[allow(unused_imports)] // (until V10)
pub use win::dirs;
#[cfg(all(windows, not(test)))]
pub use wants::wants;
#[cfg(all(windows, not(test)))]
pub use win::{come_first, give_way, loaded_modules, may_go_away, preload, Paint, Win};

/// (What is lost of a mapped file reads as zeros there: `dfv_engine::mapped`.)
#[cfg(all(unix, not(test)))]
pub fn may_go_away(_: &std::path::Path) -> bool {
    false
}

/// The colours and the size of the text that the user has set for all programs. (On
/// Linux and macOS R7b asks for them.)
#[cfg(all(unix, not(test)))]
pub fn wants() -> super::ui::style::Wants {
    super::ui::style::Wants::NOTHING
}

#[cfg(all(unix, not(test)))]
pub use dialogs::{answer, ask, file_dialog, give_up};
#[cfg(test)]
pub use null::{answer, file_dialog, give_up};
#[cfg(all(unix, not(test)))]
pub use shell::{open_in_viewer, open_with_default, reveal};
// (`self`: the crate has the same name.)
#[cfg(unix)]
pub use self::winit::run;
#[cfg(all(unix, not(test)))]
pub use self::winit::{come_first, loaded_modules, preload, probe, Paint, Win};

#[cfg(all(target_os = "linux", not(test)))]
pub use linux::{dirs, give_way};
#[cfg(all(target_os = "macos", not(test)))]
pub use mac::{dirs, give_way};
// (Asked of the disk: the tests ask it, too.)
#[cfg(target_os = "macos")]
pub use mac::name_on_disk;

/// What the viewer's own threads tell its window (`Win::post`), and what it
/// tells itself for after the messages waiting now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Msg {
    /// The file is open (its header known), or it could not be.
    Opened,
    /// The load of the picture opened as `token` has ended.
    Loaded { token: u64 },
    /// Show the back buffer again.
    Repaint,
    /// The first picture is on the screen: the steps that waited for it.
    AfterFirst,
    /// More of the zoom levels are built.
    Bands,
    /// A preview kept from last time has been read.
    Preview,
    /// The next picture was shown from the cache: its words, and the cache's next steps.
    Hit,
    /// The first frame, drawn by its own thread, is ready.
    First,
    /// Activate the window now.
    Activate,
    /// A part of a picture held reduced has been read at full size.
    Region,
    /// A tool's own thread has news for it (how far a save is, a preview made):
    /// its `tick` is called.
    Tool,
    /// Test pipe: the job (`testctl::Job`) at this address, answered at once.
    Test { job: usize },
    /// Test pipe: everything posted before number `n` has been handled.
    Sync { n: u64 },
}

/// The pointer's shapes.
#[allow(dead_code)] // (until V6 and V8)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cursor {
    #[default]
    Arrow,
    /// Over something to click, and the crop box's turn handle.
    Hand,
    /// While the picture is dragged.
    Grab,
    Move,
    /// The corners and edges of a level crop box.
    SizeNwSe,
    SizeNeSw,
    SizeVertical,
    SizeHorizontal,
    /// The same of a turned one.
    Cross,
    /// Over a field to type in.
    Text,
}

/// What the pointer did. The button is always the left one: the others only
/// ever move the picture, and no tool hears of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pointer {
    Press,
    DoubleClick,
    Move,
    Release,
}

/// The keys that do something here. A key that types gives `Char`, as typed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    F11,
}

/// The keys held down with it. `ctrl` is Command on macOS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
}

/// What a second window hears (`Win::second`). Positions are client pixels.
#[allow(dead_code)] // (until V10)
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// From a press to its release also from outside the window.
    Pointer { what: Pointer, x: i32, y: i32, mods: Mods },
    /// The pointer has left the window, or the system took it away while the
    /// button was held: no `Release` comes.
    Left,
    /// `delta`: 120 for a notch of the wheel, away from the user.
    Wheel { x: i32, y: i32, delta: i32, mods: Mods },
    /// `repeat`: the key is still held and the system sends it again.
    Key { key: Key, mods: Mods, repeat: bool },
    /// The time of `Win::timer` has come.
    Timer(usize),
    /// `Msg::Tool` was posted to it.
    Tool,
    /// A screen reader wants this done with control `id` of its `ui::Tree`.
    Asked { id: u16, what: Asked },
    /// It has gone: `Win::close`, its own close button, or the viewer's window went.
    Closed,
}

/// What a second window shows and does. It is called on the viewer's thread,
/// never before `Win::second` has given the window, and never while another
/// call is under way: so from inside a call ask for `invalidate`, not `update`,
/// and ask the user nothing.
#[allow(dead_code)] // (until V10)
pub trait Second {
    /// Draw `part`; the rest of `buf`, which is as big as the window's client
    /// area, is as it was drawn before. (In a new size it is all of it.)
    fn draw(&mut self, buf: &mut BackBuffer, part: Rect);

    fn hear(&mut self, event: Event);

    /// The pointer's shape where it is now.
    fn cursor(&self) -> Cursor {
        Cursor::Arrow
    }

    /// What is in it, for a screen reader: asked only while one listens.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn parts(&self, parts: &mut Parts) {
        let _ = parts;
    }
}

/// The folders for the viewer's own files.
#[allow(dead_code)] // (until V10)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dirs {
    pub settings: PathBuf,
    pub cache: PathBuf,
    pub temp: PathBuf,
}
