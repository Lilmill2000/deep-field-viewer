//! Everything the viewer asks of the system it runs on (PHASE6_DESIGN 4.1).
//! `cfg` picks the file; the calls are plain functions and `Win` is a plain
//! number, so Windows pays nothing for it. The window's part has been brought
//! over (V1: what the window hears is `app_events`, its start and end
//! `app_start`); drawing, text and the start-up code follow with V2. The files
//! of the other systems are filled in one by one, and nothing here changes for
//! that.
#![allow(dead_code, unused_imports)] // (until V2)

use std::path::PathBuf;

mod ask;
#[cfg(any(test, unix))]
pub mod null;
#[cfg(test)]
mod null_tests;

#[cfg(windows)]
mod reveal;
#[cfg(windows)]
pub mod win;

#[cfg(unix)]
mod dialogs;
#[cfg(unix)]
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
pub mod mac_text;

pub use ask::{Answer, Ask, Buttons, Filter};

// The tests have a window that only writes down what it is asked.
#[cfg(test)]
pub use null::{ask, dirs, give_way, loaded_modules, open_with_default, preload, reveal, Paint, Win};

#[cfg(all(windows, not(test)))]
pub use ask::ask;
#[cfg(all(windows, not(test)))]
pub use reveal::{open_with_default, reveal};
#[cfg(all(windows, not(test)))]
pub use win::{dirs, give_way, loaded_modules, preload, Paint, Win};

#[cfg(all(unix, not(test)))]
pub use dialogs::ask;
#[cfg(all(unix, not(test)))]
pub use shell::{open_with_default, reveal};
#[cfg(unix)]
pub use winit::run;
#[cfg(all(unix, not(test)))]
pub use winit::{give_way, loaded_modules, preload, Paint, Win};

#[cfg(all(target_os = "linux", not(test)))]
pub use linux::dirs;
#[cfg(all(target_os = "macos", not(test)))]
pub use mac::dirs;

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
    /// Python's program is ready or has ended (`seq << 2 | kind`, its exit
    /// code). It goes with V13.
    Handoff { what: usize, code: u32 },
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

/// The folders for the viewer's own files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dirs {
    pub settings: PathBuf,
    pub cache: PathBuf,
    pub temp: PathBuf,
}
