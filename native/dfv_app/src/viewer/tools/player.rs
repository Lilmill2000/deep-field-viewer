//! Moving pictures play, Space pauses: item V14 fills this in.

use dfv_engine::anim::Frames;

use super::slot::{Shown, Tool};
use crate::viewer::render::BackBuffer;

pub struct Player {
    pub frames: Box<dyn Frames>,
    pub paused: bool,
}

impl Tool for Player {
    fn draw(&mut self, buf: &mut BackBuffer, shown: &Shown) {
        let _ = (buf, shown);
    }
}
