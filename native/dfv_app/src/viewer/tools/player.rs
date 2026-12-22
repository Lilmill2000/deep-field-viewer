//! Moving pictures play, Space pauses: item V14 fills this in.

use dfv_engine::anim::Frames;

use super::slot::{Showing, Shown, Tool};
use crate::viewer::render::{BackBuffer, Rect};

/// The player of a picture just shown, if it moves. It goes with the picture.
/// (The picture's first rows wait for this: the file is left to a thread.)
pub fn of(picture: &Showing) -> Option<Box<dyn Tool>> {
    let _ = picture;
    None
}

pub struct Player {
    pub frames: Box<dyn Frames>,
    pub paused: bool,
}

impl Tool for Player {
    fn draw(&mut self, buf: &mut BackBuffer, part: Rect, shown: &Shown) {
        let _ = (buf, part, shown);
    }
}
