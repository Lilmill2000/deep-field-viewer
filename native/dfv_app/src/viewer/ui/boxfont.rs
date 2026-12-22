//! A font whose letters are plain boxes of one size, for tests that compare
//! pixels: item V5 fills this in.

use super::Letters;
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::text::Align;

pub struct BoxFont {
    pub dpi: u32,
}

impl Letters for BoxFont {
    fn width(&self, s: &str) -> i32 {
        let _ = s;
        0
    }

    fn height(&self) -> i32 {
        0
    }

    fn draw(&mut self, buf: &mut BackBuffer, r: Rect, s: &str, colour: [u8; 3], align: Align) {
        let _ = (buf, r, s, colour, align);
    }
}
