//! Saving, from the name to the finished file: the options' dialog, progress,
//! cancel, "Open result" and "Show in folder". Item V9 fills this in.

use std::path::PathBuf;
use std::sync::atomic::AtomicI32;
use std::sync::Arc;

use dfv_engine::export::{Refusal, Request, Saved};
use dfv_engine::{Frame, Store};

use crate::viewer::os::Win;

/// A save under way on a thread of its own.
pub struct Saving {
    pub out: PathBuf,
    /// Other than 0: it stops, and leaves no file.
    pub cancel: Arc<AtomicI32>,
    /// How it ended, once it has.
    pub ended: Option<Result<Saved, Refusal>>,
}

/// Start saving the picture; None when there is no thread for it. The window
/// hears of its progress and its end by `Msg::Tool`.
pub fn start(win: Win, store: Arc<Store>, frame: Arc<Frame>, req: Request, out: PathBuf) -> Option<Saving> {
    let _ = (win, store, frame, req, out);
    None
}
