//! The engine's error, and `plain_words`: what the user is told about it
//! (design §3.3; deep_field_viewer.py:139-166).

use std::fmt;

use crate::messages;
use crate::text::{py_cut, py_join_words, py_split_words, py_strip};

/// Which Python exception class an error stands for (design §3.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// FileNotFoundError (errno ENOENT).
    FileNotFound,
    /// PermissionError (EACCES/EPERM).
    Permission,
    /// Another OSError, built from a message (errno None).
    Os,
    /// A plain ValueError: the engine's own sentence.
    Value,
    /// formats.Damaged (stops the planners).
    Damaged,
    /// formats.TooBig.
    TooBig,
    /// formats.Unreadable (reason + said).
    Unreadable,
    /// MemoryError (stops the planners).
    Memory,
    /// The load was cancelled.
    Cancelled,
    /// A library's own words, not a sentence for the user; `plain_words` wraps it.
    Internal,
}

impl ErrorKind {
    /// Python's `type(exc).__name__`, which `plain_words` shows when the text is empty.
    pub fn python_name(self) -> &'static str {
        match self {
            ErrorKind::FileNotFound => "FileNotFoundError",
            ErrorKind::Permission => "PermissionError",
            ErrorKind::Os => "OSError",
            ErrorKind::Value => "ValueError",
            ErrorKind::Damaged => "Damaged",
            ErrorKind::TooBig => "TooBig",
            ErrorKind::Unreadable => "Unreadable",
            ErrorKind::Memory => "MemoryError",
            ErrorKind::Cancelled => "Cancelled",
            ErrorKind::Internal => "RuntimeError",
        }
    }

    /// Whether Python would see a ValueError or an OSError (or a subclass):
    /// the classes whose own sentences `plain_words` passes on.
    fn value_or_os(self) -> bool {
        matches!(
            self,
            ErrorKind::Value
                | ErrorKind::Damaged
                | ErrorKind::TooBig
                | ErrorKind::Unreadable
                | ErrorKind::Os
                | ErrorKind::FileNotFound
                | ErrorKind::Permission
        )
    }
}

/// An engine error (design §3.3).
#[derive(Clone, Debug)]
pub struct Error {
    pub kind: ErrorKind,
    /// The text before "What the readers said" (Unreadable), or the whole text.
    pub reason: String,
    /// The readers' own words (Unreadable only).
    pub said: Vec<String>,
    /// `.final`: no other planner tries (imaging.py:783).
    pub final_: bool,
    /// Phase 1 only: a kind or layout left for 1.7 (WIC/libvips).
    pub needs_fallback: bool,
    /// Some only for errors carrying Windows' words (none of the engine's own).
    pub errno: Option<i32>,
}

impl Error {
    /// An error of `kind` whose whole text is `reason`.
    pub fn new(kind: ErrorKind, reason: impl Into<String>) -> Error {
        Error {
            kind,
            reason: reason.into(),
            said: Vec::new(),
            final_: false,
            needs_fallback: false,
            errno: None,
        }
    }

    /// A plain ValueError.
    pub fn value(reason: impl Into<String>) -> Error {
        Error::new(ErrorKind::Value, reason)
    }

    /// formats.Damaged.
    pub fn damaged(reason: impl Into<String>) -> Error {
        Error::new(ErrorKind::Damaged, reason)
    }

    /// formats.TooBig.
    pub fn too_big(reason: impl Into<String>) -> Error {
        Error::new(ErrorKind::TooBig, reason)
    }

    /// formats.Unreadable(reason, said).
    pub fn unreadable<S: Into<String>>(reason: impl Into<String>, said: impl IntoIterator<Item = S>) -> Error {
        Error {
            said: said.into_iter().map(Into::into).collect(),
            ..Error::new(ErrorKind::Unreadable, reason)
        }
    }

    /// MemoryError.
    pub fn memory(reason: impl Into<String>) -> Error {
        Error::new(ErrorKind::Memory, reason)
    }

    /// A library's own words.
    pub fn internal(reason: impl Into<String>) -> Error {
        Error::new(ErrorKind::Internal, reason)
    }

    /// The load was cancelled.
    pub fn cancelled() -> Error {
        Error::new(ErrorKind::Cancelled, "cancelled")
    }

    /// An OS error in Windows' words: `errno` set, the kind from the errno
    /// (ENOENT FileNotFound, EACCES/EPERM Permission, ENOMEM Memory, else Os), and
    /// the text the CRT's `strerror`. (For ENOMEM that is "Not enough space": Python's
    /// `imaging` said the disk was full when a file couldn't be made for want of memory.)
    pub fn from_errno(errno: i32) -> Error {
        let kind = match errno {
            2 => ErrorKind::FileNotFound,
            1 | 13 => ErrorKind::Permission,
            12 => ErrorKind::Memory,
            _ => ErrorKind::Os,
        };
        Error {
            errno: Some(errno),
            ..Error::new(kind, messages::crt_strerror(errno).unwrap_or(""))
        }
    }

    /// The same error, marked `.final` (no other planner tries).
    pub fn final_(mut self) -> Error {
        self.final_ = true;
        self
    }

    /// The same error, marked as left for a later fallback reader (1.7).
    pub fn fallback(mut self) -> Error {
        self.needs_fallback = true;
        self
    }

    /// The OS's `strerror` for this error's `errno`, as Python's `exc.strerror`.
    pub fn strerror(&self) -> Option<&'static str> {
        self.errno.and_then(messages::crt_strerror)
    }
}

impl fmt::Display for Error {
    /// Python's `str(exc)`: the reason, and for an Unreadable with readers'
    /// words, `"\n\nWhat the readers said:\n"` and each word line indented by two.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)?;
        if self.kind == ErrorKind::Unreadable && !self.said.is_empty() {
            f.write_str(messages::READERS_SAID)?;
            for (i, line) in self.said.iter().enumerate() {
                if i > 0 {
                    f.write_str("\n")?;
                }
                write!(f, "  {line}")?;
            }
        }
        Ok(())
    }
}

impl std::error::Error for Error {}

/// What the program was doing when the error came (Python's `doing`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Doing {
    Open,
    Read,
    Save,
    Start,
}

/// What to tell the user about an error: what went wrong and what to do
/// (port of deep_field_viewer.py:139-166).
///
/// The engine's own sentences are passed on as they are. A library's or
/// Windows' own text is never shown by itself: it follows a plain line, in
/// brackets, for whoever is asked to help.
pub fn plain_words(e: &Error, doing: Doing) -> String {
    if e.kind == ErrorKind::Memory {
        // _NO_MEMORY.get(doing, _NO_MEMORY["open"])
        return match doing {
            Doing::Read => messages::NO_MEMORY_READ,
            Doing::Save => messages::NO_MEMORY_SAVE,
            Doing::Open | Doing::Start => messages::NO_MEMORY_OPEN,
        }
        .to_string();
    }
    let full = e.to_string();
    let text = py_strip(&full);
    let system = e.errno.is_some();
    // Python splits on "\n" only here.
    let first = text.split('\n').next().unwrap_or("").trim_end_matches(crate::text::py_is_space);
    if e.kind.value_or_os() && !system && first.ends_with('.') && py_split_words(first).count() > 3 {
        return text.to_string();
    }
    let mut said: String = match e.strerror().filter(|_| system) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => {
            let joined = py_join_words(text);
            if joined.is_empty() {
                e.kind.python_name().to_string()
            } else {
                joined
            }
        }
    };
    if doing == Doing::Save {
        let low = said.to_lowercase();
        // Python also checks `exc.winerror in (39, 112)`; the engine keeps
        // only the errno, and _dosmaperr maps 112 to ENOSPC (28).
        if e.errno == Some(28) || low.contains("no space left") || low.contains("not enough space") {
            return messages::DISK_FULL.to_string();
        }
    }
    if said.chars().count() > 300 {
        said = format!("{}…", py_cut(&said, 300));
    }
    let (unexpected, who) = match doing {
        Doing::Open => (messages::UNEXPECTED_OPEN, messages::WHO_READER),
        Doing::Read => (messages::UNEXPECTED_READ, messages::WHO_READER),
        Doing::Save => (messages::UNEXPECTED_SAVE, messages::WHO_WRITER),
        Doing::Start => (messages::UNEXPECTED_START, messages::WHO_START),
    };
    format!("{unexpected}\n({who}: {said})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_sentence_passes_through() {
        let e = Error::value(messages::NO_PIXELS);
        assert_eq!(plain_words(&e, Doing::Open), messages::NO_PIXELS);
        let e = Error::new(ErrorKind::FileNotFound, messages::GONE);
        assert_eq!(plain_words(&e, Doing::Open), messages::GONE);
        let e = Error::damaged(messages::damaged_said("Premature end of JPEG file"));
        assert_eq!(plain_words(&e, Doing::Read), e.reason);
        // Surrounding whitespace is stripped, as Python's str.strip().
        let e = Error::value(format!("  {}\n", messages::FOLDER));
        assert_eq!(plain_words(&e, Doing::Open), messages::FOLDER);
    }

    #[test]
    fn library_line_is_wrapped() {
        let e = Error::value("cannot reshape array of size 5 into shape (2,3)");
        assert_eq!(
            plain_words(&e, Doing::Open),
            format!(
                "{}\n(What the reader said: cannot reshape array of size 5 into shape (2,3))",
                messages::UNEXPECTED_OPEN
            )
        );
        // Internal errors are always wrapped, even if they read like a sentence.
        let e = Error::internal("The decoder stopped for a reason of its own.");
        assert_eq!(
            plain_words(&e, Doing::Read),
            format!(
                "{}\n(What the reader said: The decoder stopped for a reason of its own.)",
                messages::UNEXPECTED_READ
            )
        );
        // Three words with a full stop are not a sentence of the engine's.
        let e = Error::value("bad huffman table.");
        assert!(plain_words(&e, Doing::Open).ends_with("(What the reader said: bad huffman table.)"));
        // Whitespace collapses, as " ".join(text.split()).
        let e = Error::internal("a  run\n of rows");
        assert!(plain_words(&e, Doing::Save).ends_with("\n(What the writer said: a run of rows)"));
        assert!(plain_words(&e, Doing::Start).starts_with(messages::UNEXPECTED_START));
        assert!(plain_words(&e, Doing::Start).ends_with("\n(What went wrong: a run of rows)"));
    }

    #[test]
    fn windows_words_are_wrapped() {
        // An errno-carrying error is never passed through, and its strerror is `said`.
        let e = Error {
            reason: "Some long sentence from somewhere that ends here.".into(),
            ..Error::from_errno(13)
        };
        assert_eq!(
            plain_words(&e, Doing::Open),
            format!("{}\n(What the reader said: Permission denied)", messages::UNEXPECTED_OPEN)
        );
    }

    #[test]
    fn memory_and_disk_full() {
        assert_eq!(plain_words(&Error::from_errno(12), Doing::Save), messages::NO_MEMORY_SAVE);
        let e = Error::memory(messages::NO_MEMORY_TO_READ);
        assert_eq!(plain_words(&e, Doing::Open), messages::NO_MEMORY_OPEN);
        assert_eq!(plain_words(&e, Doing::Read), messages::NO_MEMORY_READ);
        assert_eq!(plain_words(&e, Doing::Save), messages::NO_MEMORY_SAVE);
        assert_eq!(plain_words(&e, Doing::Start), messages::NO_MEMORY_OPEN);
        assert_eq!(plain_words(&Error::from_errno(28), Doing::Save), messages::DISK_FULL);
        assert_eq!(plain_words(&Error::internal("write failed: no space left"), Doing::Save), messages::DISK_FULL);
        assert_ne!(plain_words(&Error::from_errno(28), Doing::Open), messages::DISK_FULL);
    }

    #[test]
    fn said_is_cut_at_300_characters() {
        let e = Error::internal("é".repeat(400));
        let s = plain_words(&e, Doing::Read);
        assert!(s.ends_with(&format!("({}: {}…)", messages::WHO_READER, "é".repeat(300))));
        let e = Error::internal("é".repeat(300));
        assert!(plain_words(&e, Doing::Read).ends_with(&format!("{})", "é".repeat(300))));
    }

    #[test]
    fn empty_text_gives_the_class_name() {
        let e = Error::internal("  ");
        assert!(plain_words(&e, Doing::Open).ends_with("(What the reader said: RuntimeError)"));
    }

    #[test]
    fn unreadable_display_is_pythons_layout() {
        // formats.Unreadable(reason, said): reason + "\n\nWhat the readers said:\n"
        // + "\n".join(f"  {line}" for line in said)
        let e = Error::unreadable(messages::VARIETY_CANT_DECODE, ["zune-jpeg: unsupported marker", "libvips: other"]);
        assert_eq!(
            e.to_string(),
            format!(
                "{}\n\nWhat the readers said:\n  zune-jpeg: unsupported marker\n  libvips: other",
                messages::VARIETY_CANT_DECODE
            )
        );
        // Without said, just the reason.
        let e = Error::unreadable(messages::NOT_A_PICTURE, Vec::<String>::new());
        assert_eq!(e.to_string(), messages::NOT_A_PICTURE);
        // plain_words passes it on whole: its first line is the engine's sentence.
        let e = Error::unreadable(messages::VARIETY_CANT_DECODE, ["zune-jpeg: unsupported marker"]);
        assert_eq!(plain_words(&e, Doing::Open), e.to_string());
    }
}
