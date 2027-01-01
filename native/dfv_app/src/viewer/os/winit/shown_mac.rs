//! What a window shows on a Mac: `mac_present`'s layer in its view, and nothing of
//! softbuffer's, whose layer would lie under it (`shown.rs` is the others').

use std::sync::Arc;

use ::winit::event_loop::OwnedDisplayHandle;
use ::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use ::winit::window::Window;

use super::super::mac_present::Layer;
use super::super::mac_text;
use crate::viewer::render::{BackBuffer, Rect};

/// (The others' connection to the window system: a layer needs none.)
pub struct Screen;

impl Screen {
    pub fn new(_: OwnedDisplayHandle) -> Result<Screen, &'static str> {
        Ok(Screen)
    }
}

pub struct Shown {
    // (They go in this order: the layer before the view it is in.)
    layer: Layer,
    _window: Arc<dyn Window>,
}

impl Shown {
    pub fn new(_: &Screen, window: Arc<dyn Window>) -> Result<Shown, &'static str> {
        let layer = match window.window_handle().map(|h| h.as_raw()) {
            // SAFETY: winit's view, which `_window` keeps longer than the layer.
            Ok(RawWindowHandle::AppKit(h)) => unsafe { Layer::new(h.ns_view) },
            _ => None,
        };
        Ok(Shown { layer: layer.ok_or("the window has no layer")?, _window: window })
    }

    /// (Its surfaces come with the first picture.)
    pub fn ready(&mut self, _: (i32, i32)) {}

    /// As the others' `show`. Without memory for it the screen stays as it was, until
    /// the next time.
    pub fn show(&mut self, buf: &BackBuffer, over: &[(Rect, Vec<u8>)], parts: Option<Vec<Rect>>, dpi: u32, _: impl FnOnce()) -> Result<bool, &'static str> {
        let whole = Rect { x: 0, y: 0, w: buf.w, h: buf.h };
        let done = self.layer.present(buf, over, parts.as_deref().unwrap_or(&[whole]), dpi);
        mac_text::first(3);
        Ok(done)
    }
}
