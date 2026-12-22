//! The crop box on the picture: drawn, dragged, turned (deep_field_viewer.py
//! 685-930). Item V8 fills this in.

use super::cropbox::CropBox;
use super::slot::{Shown, Tool};
use crate::viewer::render::BackBuffer;

pub struct Overlay {
    pub crop: CropBox,
    /// Lines at the thirds.
    pub thirds: bool,
    /// The trim line's place, as shares of the box's width and height.
    pub safe: Option<(f64, f64)>,
    /// A save is running: the box stays as it is.
    pub locked: bool,
}

impl Tool for Overlay {
    fn draw(&mut self, buf: &mut BackBuffer, shown: &Shown) {
        let _ = (buf, shown);
    }
}
