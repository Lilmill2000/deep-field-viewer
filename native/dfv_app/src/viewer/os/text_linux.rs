//! Words on Linux, with the names of `text.rs`: fontconfig, loaded at run time,
//! finds the font and swash draws it; without a font, letters built in. Item L2
//! fills this in.

use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::text::Align;

/// The window's font at one size.
pub struct Font {
    pub dpi: u32,
}

impl Font {
    /// 9 points at `dpi`; None when there is no font at all.
    pub fn new(dpi: u32) -> Option<Font> {
        let _ = dpi;
        None
    }

    pub fn width(&self, s: &str) -> i32 {
        let _ = s;
        0
    }

    /// The height of a line.
    pub fn height(&self) -> i32 {
        0
    }

    /// `s` cut to `width` pixels, with "\u{2026}" after it when it was cut.
    pub fn elided(&self, s: &str, width: i32) -> String {
        let _ = width;
        s.to_string()
    }
}

/// Words drawn into a back buffer.
pub struct Painter<'a> {
    buf: &'a BackBuffer,
    font: &'a Font,
}

impl<'a> Painter<'a> {
    pub fn new(buf: &'a BackBuffer, font: &'a Font) -> Option<Painter<'a>> {
        Some(Painter { buf, font })
    }

    pub fn text(&mut self, r: Rect, s: &str, colour: [u8; 3], align: Align) {
        let _ = (self.buf, self.font, r, s, colour, align);
    }
}
