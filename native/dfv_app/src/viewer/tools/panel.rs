//! The crop and export panel, made of `ui`'s controls and `model`: item V11
//! fills this in.

use super::model::Model;
use super::slot::{Shown, Tool};
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::ui::Tree;

/// The panel's width at 96 dpi.
pub const WIDTH: f64 = 357.0;

pub struct Panel {
    pub model: Model,
    pub tree: Tree,
}

impl Tool for Panel {
    fn draw(&mut self, buf: &mut BackBuffer, part: Rect, shown: &Shown) {
        let _ = (buf, part, shown);
    }
}
