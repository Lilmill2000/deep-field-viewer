//! The back buffer on macOS' screen, through a layer tagged sRGB, so that the
//! system shows its colours right. Item L3 fills this in.

use std::ptr::NonNull;

use crate::viewer::render::{BackBuffer, Rect};

/// The layer of the window's view.
pub struct Layer {}

impl Layer {
    /// `view`: the window's NSView, which must outlive this.
    ///
    /// # Safety
    /// `view` is an NSView.
    pub unsafe fn new(view: NonNull<std::ffi::c_void>) -> Option<Layer> {
        let _ = view;
        None
    }

    /// Show the back buffer with `over` on top of it; `parts` is what has changed.
    pub fn present(&mut self, buf: &BackBuffer, over: &[(Rect, Vec<u8>)], parts: &[Rect], dpi: u32) -> bool {
        let _ = (buf, over, parts, dpi);
        false
    }
}
