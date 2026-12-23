//! The questions the viewer asks in a dialog of the system. They are asked
//! outside any handler, with nothing of the viewer borrowed, as a dialog runs
//! the window's messages itself. L4 has the other systems' in `dialogs`.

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
    #[allow(dead_code)] // (until V9)
    YesNo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    /// Which file to open, starting in `folder`.
    Open { title: String, folder: PathBuf, filters: Vec<Filter> },
    /// Where to save: `start` is the folder and the name offered, `chosen` the
    /// filter picked at first. A name typed without an extension gets the
    /// picked filter's first one ("*.png": .png), and before a file is replaced
    /// the dialog asks by itself.
    #[allow(dead_code)] // (until V9)
    Save { title: String, start: PathBuf, filters: Vec<Filter>, chosen: usize },
    /// A message box; `error`: with the sign of an error.
    Message { title: String, text: String, buttons: Buttons, error: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The file, and the filter picked in the end.
    File {
        path: PathBuf,
        #[allow(dead_code)] // (until V9)
        filter: usize,
    },
    Yes,
    No,
    /// Closed without an answer, or the dialog couldn't be shown. ("OK" too:
    /// there is nothing to decide.)
    Cancelled,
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
        Ask::Open { .. } | Ask::Save { .. } => match crate::viewer::input::choose_file(owner, question) {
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
