//! The questions the viewer asks in a dialog of the system. They are asked
//! outside any handler, with nothing of the viewer borrowed, as a dialog runs
//! the window's messages itself. The other systems' are in `dialogs`: those can't,
//! and answer later (`viewer::asked`).

use std::path::PathBuf;

/// One line of a file dialog's list of types: its words and its patterns ("*.png").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter {
    pub label: String,
    pub patterns: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Buttons {
    Ok,
    YesNo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    /// Which file to open, starting in `folder`.
    Open { title: String, folder: PathBuf, filters: Vec<Filter> },
    /// Which folder, starting in `folder`. (`Answer::File`, with 0 as its filter.)
    Folder { title: String, folder: PathBuf },
    /// Where to save: `start` is the folder and the name offered, `chosen` the
    /// filter picked at first. A name typed without an extension gets the
    /// picked filter's first one ("*.png": .png), and before a file is replaced
    /// the dialog asks by itself.
    Save { title: String, start: PathBuf, filters: Vec<Filter>, chosen: usize },
    /// A message box; `error`: with the sign of an error.
    Message { title: String, text: String, buttons: Buttons, error: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The file, and the filter picked in the end.
    File {
        path: PathBuf,
        filter: usize,
    },
    Yes,
    No,
    /// Closed without an answer, or the dialog couldn't be shown. ("OK" too:
    /// there is nothing to decide.)
    Cancelled,
    /// Linux and macOS: the dialog is open, and `os::answer` will say. What a
    /// tool's `Desk::outside` gives back as `Told::Answer` it never sees as this;
    /// nothing else may ask.
    #[cfg(any(test, unix))]
    Later,
    /// Linux: the file dialog has gone without a file, and the desktop doesn't say
    /// whether the user closed it or it broke. (Whoever asked gets `Cancelled`, and
    /// the user a line about it: `viewer::asked`.)
    #[cfg(any(test, target_os = "linux"))]
    Ended,
}

/// Ask over the window `win` and wait for the answer.
#[cfg(windows)]
#[cfg_attr(test, allow(dead_code))]
pub fn ask(win: super::Win, question: &Ask) -> Answer {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDNO, IDYES, MB_ICONERROR, MB_OK, MB_YESNO};
    let owner = HWND(win.0 as *mut _);
    match question {
        Ask::Open { .. } | Ask::Folder { .. } | Ask::Save { .. } => match crate::viewer::input::choose_file(owner, question) {
            Some((path, filter)) => Answer::File { path, filter },
            None => Answer::Cancelled,
        },
        Ask::Message { title, text, buttons, error } => {
            let (title, text) = (super::win::wide(title), super::win::wide(text));
            let mut style = match buttons {
                Buttons::Ok => MB_OK,
                Buttons::YesNo => MB_YESNO,
            };
            if *error {
                style |= MB_ICONERROR;
            }
            // SAFETY: NUL-terminated texts; our own window as owner.
            match unsafe { MessageBoxW(Some(owner), PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()), style) } {
                IDYES => Answer::Yes,
                IDNO => Answer::No,
                _ => Answer::Cancelled,
            }
        }
    }
}
