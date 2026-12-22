//! The back buffer on macOS' screen, through a layer tagged sRGB, so that the
//! system shows its colours right. Item L3 fills this in.

use crate::viewer::render::{BackBuffer, Rect};

/// The layer of the window's view.
pub struct Layer {}

impl Layer {
    /// `view`: the window's NSView.
    pub fn new(view: *mut std::ffi::c_void) -> Option<Layer> {
        let _ = view;
        None
    }

    /// Show the buffer; `part` is what has changed.
    pub fn present(&mut self, buf: &mut BackBuffer, part: Rect) {
        let _ = (buf, part);
    }
}
