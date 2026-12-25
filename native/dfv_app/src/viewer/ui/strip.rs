//! The strips (`chrome`'s toolbar and status bar, `fullscreen`'s bar) in the colours
//! the user has set. Their drawing stays as it is and names `chrome`'s constants: it
//! draws into a `Strip`, which puts the theme's colour in the place of each
//! (`style::strips`). Without a contrast theme they are the constants themselves.

use std::ops::{Deref, DerefMut};

use super::style::strips;
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::text::{self, Align, Font};

pub struct Strip<'a>(pub &'a mut BackBuffer);

impl Deref for Strip<'_> {
    type Target = BackBuffer;

    fn deref(&self) -> &BackBuffer {
        self.0
    }
}

impl DerefMut for Strip<'_> {
    fn deref_mut(&mut self) -> &mut BackBuffer {
        self.0
    }
}

impl Strip<'_> {
    pub fn fill(&mut self, r: Rect, c: [u8; 3]) {
        self.0.fill(r, strips(c));
    }
}

/// `text::Painter` in such a strip.
pub struct Painter<'a>(text::Painter<'a>);

impl<'a> Painter<'a> {
    pub fn new(buf: &'a mut BackBuffer, font: &'a Font) -> Option<Painter<'a>> {
        text::Painter::new(buf, font).map(Painter)
    }

    pub fn text(&mut self, r: Rect, s: &str, colour: [u8; 3], align: Align) {
        self.0.text(r, s, strips(colour), align);
    }
}
