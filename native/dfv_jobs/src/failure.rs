//! What is told of a picture that can't be opened, read or saved.

use std::path::Path;

use dfv_engine::{plain_words, Doing, Error};

use crate::exit::EXIT_FAILED;
use crate::{json, words};

/// `os.path.basename` (ntpath): the part after the last `\` or `/`, and
/// after a drive's colon.
pub fn base_name(path: &str) -> &str {
    let after_drive = match path.as_bytes() {
        [_, b':', ..] => &path[2..],
        _ => path,
    };
    after_drive.rsplit(['\\', '/']).next().unwrap_or(after_drive)
}

/// The base name of a path as given (`os.path.basename`).
pub fn name_of(path: &Path) -> String {
    base_name(&path.to_string_lossy()).to_string()
}

/// What the app tells the user about an engine error, and the exit code.
pub struct Failure {
    /// The window's words (A.2): the frame and `plain_words`.
    pub text: String,
    /// What goes to stderr: `text`.
    pub said: String,
    pub exit: i32,
}

/// `Can't open {name}:` / `Couldn't read {name}:` + `plain_words`; exit 1.
pub fn failure(e: &Error, doing: Doing, name: &str) -> Failure {
    let words = plain_words(e, doing);
    let text = match doing {
        Doing::Read => words::couldnt_read(name, &words),
        Doing::Save => words::couldnt_save(name, &words),
        Doing::Open | Doing::Start => words::cant_open(name, &words),
    };
    Failure { said: text.clone(), text, exit: EXIT_FAILED }
}

/// The error's fields of the JSON (§7.1), for `decode` and `info --json`.
pub fn put_error(o: &mut json::Obj, e: &Error, doing: Doing, f: &Failure) {
    o.put("error", json::str(&e.to_string()))
        .put("error_kind", json::str(e.kind.python_name()))
        .put("doing", json::str(if doing == Doing::Read { "read" } else { "open" }))
        .put("text", json::str(&f.text));
}
