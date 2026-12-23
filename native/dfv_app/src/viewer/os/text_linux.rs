//! Words on Linux, with the names of `text.rs`: fontconfig, loaded at run time,
//! finds the font and swash draws it; without a font, letters built in. Item L2
//! fills this in. Until then the letters are the tests' boxes: without words
//! there would be no buttons, and no bar in full screen.

use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::text::Align;
use crate::viewer::ui::boxfont::BoxFont;
use crate::viewer::ui::Letters;

/// The window's font at one size.
pub struct Font {
    pub dpi: u32,
}

impl Font {
    /// 9 points at `dpi`; None when there is no font at all.
    pub fn new(dpi: u32) -> Option<Font> {
        Some(Font { dpi })
    }

    fn boxes(&self) -> BoxFont {
        BoxFont { dpi: self.dpi }
    }

    pub fn width(&self, s: &str) -> i32 {
        self.boxes().width(s)
    }

    /// The height of a line.
    pub fn height(&self) -> i32 {
        self.boxes().height()
    }
}

/// Words drawn into a back buffer (`BackBuffer::pixels`).
pub struct Painter<'a> {
    buf: &'a mut BackBuffer,
    font: &'a Font,
}

impl<'a> Painter<'a> {
    pub fn new(buf: &'a mut BackBuffer, font: &'a Font) -> Option<Painter<'a>> {
        Some(Painter { buf, font })
    }

    /// Draw `s` in `r` (client pixels), as one line, cut where `r` ends.
    pub fn text(&mut self, r: Rect, s: &str, colour: [u8; 3], align: Align) {
        self.font.boxes().draw(self.buf, r, s, colour, align);
    }
}
