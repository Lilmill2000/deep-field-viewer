//! How a tool sits in the window: item V3 fills this in and has the viewer
//! hand its events on.

use crate::viewer::os::{Cursor, Key, Mods, Pointer};
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::view::View;

/// What the window shows of the picture now.
#[derive(Clone, Copy, Debug)]
pub struct Shown {
    /// Where the picture is drawn, in client pixels.
    pub canvas: Rect,
    pub view: View,
    /// The picture's size.
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
}

/// What a tool made of an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Took {
    /// Not the tool's: the viewer does with it what it always does.
    No,
    /// Taken, and nothing looks different.
    Yes,
    /// Taken: draw this part again.
    Redraw(Rect),
}

/// A tool in the window. Positions are client pixels.
pub trait Tool {
    fn pointer(&mut self, what: Pointer, x: i32, y: i32, mods: Mods, shown: &Shown) -> Took {
        let _ = (what, x, y, mods, shown);
        Took::No
    }

    /// The pointer's shape at (x, y), asked after each event; None: the viewer's own.
    fn cursor(&self, x: i32, y: i32, shown: &Shown) -> Option<Cursor> {
        let _ = (x, y, shown);
        None
    }

    /// `delta`: 120 for a notch of the wheel, away from the user.
    fn wheel(&mut self, x: i32, y: i32, delta: i32, mods: Mods, shown: &Shown) -> Took {
        let _ = (x, y, delta, mods, shown);
        Took::No
    }

    fn key(&mut self, key: Key, mods: Mods, shown: &Shown) -> Took {
        let _ = (key, mods, shown);
        Took::No
    }

    /// The time this tool had asked for has come (`due`), or a thread of its
    /// own has posted `Msg::Tool`.
    fn tick(&mut self, shown: &Shown) -> Took {
        let _ = shown;
        Took::No
    }

    /// Milliseconds until `tick` is wanted; None: not at all, and no timer runs.
    fn due(&self) -> Option<u32> {
        None
    }

    /// Something is being saved or made: no other picture is opened meanwhile.
    fn busy(&self) -> bool {
        false
    }

    /// Draw over the picture that is in the buffer already.
    fn draw(&mut self, buf: &mut BackBuffer, shown: &Shown);
}
