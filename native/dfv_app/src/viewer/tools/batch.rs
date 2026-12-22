//! Several files dropped with the panel open: their list and one button that
//! converts them all (`crate::batch`). Item B2 fills this in.

use std::path::PathBuf;

use super::slot::{Shown, Tool};
use crate::viewer::render::BackBuffer;

pub struct Dropped {
    pub files: Vec<PathBuf>,
}

impl Tool for Dropped {
    fn draw(&mut self, buf: &mut BackBuffer, shown: &Shown) {
        let _ = (buf, shown);
    }
}
