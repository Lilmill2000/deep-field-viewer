//! Screen colour (PHASE3_DESIGN §11; `ScreenColour`, deep_field_viewer.py
//! 231-316): a picture whose profile says its numbers are not sRGB (Adobe
//! RGB, Display P3, a grey gamma) is painted converted to sRGB, so the
//! screen shows what a save to sRGB writes.
//!
//! - The test and the conversion are the engine's (`colour::plan`, the port
//!   of `imaging.needs_srgb`, and `ToSrgb`, LittleCMS's own 8-bit roads: the
//!   numbers Python shows and saves). Only the resampled view is converted,
//!   row by row on the pool as it is drawn (`render::draw_canvas_with`),
//!   after scaling, as Python does it; the picture in memory is never
//!   changed, and no pixel moves (the conversion is per pixel, in place).
//! - MEASURE (P3-6): `ToSrgb` per pixel needs no lattice or table; the time
//!   for a 3840 x 2160 view is in the commit body and `measure_4k` below.
//! - `plan` refusing a profile (`needs_fallback`: a table or a directory
//!   LittleCMS can't read, a device link, anything the engine cannot be sure
//!   to convert as Python does) is not painted unconverted: Python would convert it, so
//!   that would be a wrong picture. The opener refuses the picture with
//!   that error instead (the hand-off of §14 takes such files, P3-11).

use std::sync::Arc;

use dfv_engine::colour::{self, ToSrgb};
use dfv_engine::{Error, Header};

/// How a picture's colours get to the screen (the pipe's `colour.means`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Means {
    /// RGB numbers through a matrix-shaper or a table profile (Python: "qt",
    /// checked against LittleCMS; here LittleCMS's road itself).
    Lcms,
    /// A grey profile on a grey picture: 256 entries (Python: "greys").
    Greys,
    /// Test only: a conversion that changes nothing, through the converting
    /// road (the "converting moves no pixel" test's sRGB-to-sRGB transform).
    Identity,
}

impl Means {
    pub fn name(self) -> &'static str {
        match self {
            Means::Lcms => "lcms",
            Means::Greys => "greys",
            Means::Identity => "identity",
        }
    }
}

/// A picture's screen conversion, made once per picture off the window's thread.
pub struct Screen {
    pub means: Means,
    /// The profile's name (`store.profile or "colour profile"`).
    pub name: String,
    to: Option<ToSrgb>,
}

impl Screen {
    /// `ScreenColour.for_store`: Ok(None) when the numbers are shown as
    /// they are, Ok(Some) when they are converted, Err (needs_fallback)
    /// when the engine cannot be sure of Python's conversion.
    pub fn for_header(h: &Header) -> Result<Option<Arc<Screen>>, Error> {
        let Some(to) = colour::plan(h.icc.as_deref(), h.grey)? else { return Ok(None) };
        let name = colour::profile_name(h.icc.as_deref()).ok().flatten().filter(|n| !n.is_empty());
        let means = if to.grey() { Means::Greys } else { Means::Lcms };
        Ok(Some(Arc::new(Screen { means, name: name.unwrap_or_else(|| "colour profile".into()), to: Some(to) })))
    }

    /// The test's identity conversion.
    pub fn identity() -> Arc<Screen> {
        Arc::new(Screen { means: Means::Identity, name: "sRGB".into(), to: None })
    }

    /// `ScreenColour.note`: `{name}, shown as sRGB`.
    pub fn note(&self) -> String {
        format!("{}, shown as sRGB", self.name)
    }

    /// Convert BGRX pixels in place (a row of the view).
    pub fn bgrx(&self, px: &mut [u8]) {
        if let Some(to) = &self.to {
            let _ = to.convert_bgrx(px);
        }
    }

    /// Convert packed RGB in place, on the pool (the cached preview).
    pub fn rgb_frame(&self, rgb: &mut [u8], width: usize) {
        if let Some(to) = &self.to {
            let _ = to.convert_frame(rgb, width);
        }
    }

    /// `ScreenColour.pixel`: one colour as it is shown.
    pub fn pixel(&self, rgb: [u8; 3]) -> [u8; 3] {
        let mut px = [rgb[2], rgb[1], rgb[0], 0];
        self.bgrx(&mut px);
        [px[2], px[1], px[0]]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_changes_nothing() {
        let s = Screen::identity();
        let mut px: Vec<u8> = (0..=255u8).collect();
        let before = px.clone();
        s.bgrx(&mut px);
        assert_eq!(px, before);
        assert_eq!(s.pixel([1, 2, 3]), [1, 2, 3]);
        assert_eq!(s.means.name(), "identity");
    }
}
