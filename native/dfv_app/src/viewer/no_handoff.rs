//! `handoff.rs` and `section.rs` where there is no Python program to hand a
//! picture to: under both names, what the viewer's other files use of them. It
//! goes with them (V13).

use std::path::Path;
use std::sync::Arc;

use super::os::Win;
use super::{words, App};

/// The picture in shared memory: never made.
pub enum Section {}

impl Section {
    pub fn size(&self) -> u64 {
        match *self {}
    }
}

/// A running child: there is none.
#[allow(dead_code)]
pub struct Child {
    pub section: Option<Arc<Section>>,
}

/// What a child would have the window do.
#[derive(Clone, Copy, Debug)]
pub enum Move {}

pub fn apply(_: Win, m: Move) {
    match m {}
}

/// No refusal goes to Python: the viewer says it itself.
pub(super) fn goes_to_python(_: &dfv_engine::Error) -> bool {
    false
}

impl App {
    /// C or Ctrl+S: as on a PC without the tools.
    pub(super) fn request_tool(&mut self, _: words::Act) -> bool {
        if self.picture.is_none() {
            return false;
        }
        self.say(words::TOOLS_MISSING.into());
        self.queue_box(words::TOOLS_MISSING.into());
        self.refresh_chrome(false);
        true
    }

    pub(super) fn tool_wait_check(&mut self) {}

    pub(super) fn start_fallback(&mut self, _: &Path, _: &str, _: &dfv_engine::Error) -> bool {
        false
    }

    pub(super) fn on_handoff(&mut self, _: usize, _: u32) -> bool {
        false
    }

    pub(super) fn handoff_json(&self) -> String {
        r#"{"state":"idle"}"#.into()
    }

    pub(super) fn section_json(&mut self, _: bool) -> String {
        r#"{"section":null}"#.into()
    }
}
