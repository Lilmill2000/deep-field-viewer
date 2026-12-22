//! `convert` of many files into one folder (PHASE6_DESIGN 6.5). `args` reads
//! the command line into a `Batch`, B1 fills in the work; the window's list of
//! dropped files (B2) uses the same.
#![allow(dead_code)] // (until B1)

use std::ffi::OsString;

use crate::args::Convert;
use crate::trace::Trace;

/// `--if-exists`: what to do when a file of the new name is there already.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IfExists {
    Skip,
    /// Save beside it: "name (2).png".
    Rename,
    /// The only one that may write over a source.
    Replace,
}

/// `convert <files or folders>... --to KEY --out FOLDER`.
#[derive(Clone, Debug, PartialEq)]
pub struct Batch {
    /// Files and folders, as given.
    pub inputs: Vec<OsString>,
    pub out: OsString,
    /// Folders inside the folders too.
    pub recurse: bool,
    pub if_exists: IfExists,
    /// The options for each file; `format` is `--to`'s. Its `input` and
    /// `output` are filled in for each file in turn.
    pub each: Convert,
}

/// Convert them all; a bad file is named and the rest goes on. Gives the exit
/// code: `EXIT_FAILED` when any failed, `EXIT_CANCELLED` after Ctrl+C.
pub fn run(batch: &Batch, trace: &mut Trace) -> i32 {
    let _ = (batch, trace);
    crate::tell(&crate::words::not_yet("convert many pictures at once"));
    crate::EXIT_NOT_YET
}
