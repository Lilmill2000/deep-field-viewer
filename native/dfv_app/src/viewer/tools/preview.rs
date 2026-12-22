//! The export as it will be, beside the picture before encoding
//! (deep_field_viewer.py 934-1238, 2576-2691): item V10 fills this in.

use dfv_engine::export::Request;

use super::slot::{Shown, Tool};
use crate::viewer::render::{BackBuffer, Rect};

/// An export of up to this many pixels is previewed whole; of a bigger one, a
/// piece of `SIDE` x `SIDE` pixels.
pub const MOST: u64 = 16_000_000;
pub const SIDE: u32 = 4000;

pub struct Preview {
    pub req: Request,
}

impl Tool for Preview {
    fn draw(&mut self, buf: &mut BackBuffer, part: Rect, shown: &Shown) {
        let _ = (buf, part, shown);
    }
}
