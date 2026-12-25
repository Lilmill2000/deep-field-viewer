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
//! - A profile there is no way from (damaged, a device link, of a kind not
//!   followed) is no reason not to show the picture: `plan` gives none, and it
//!   is painted unconverted (P5-9).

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
    /// they are, Ok(Some) when they are converted.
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
    use std::path::Path;
    use std::sync::atomic::AtomicI32;
    use std::time::{Duration, Instant};

    use dfv_engine::colour::adobe_rgb::{self, PROFILE};
    use dfv_engine::export::{geometry::View, jpeg};
    use dfv_engine::{Budget, Store};

    use super::super::app_start::{pictures, Viewer};
    use super::super::{previews, with_app};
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

    /// A JPEG of strong colours; `says`: what EXIF calls them (ColorSpace, the
    /// interoperability index); `profile`: the one in the file.
    fn photo(at: &Path, w: u32, h: u32, says: Option<(u16, &[u8; 4])>, profile: Option<&[u8]>) {
        let px: Vec<u8> = (0..h).flat_map(|y| (0..w).flat_map(move |x| [(x * 255 / w) as u8, (y * 255 / h) as u8, 60])).collect();
        let view = View { data: &px, stride: w as usize * 3, w, h };
        jpeg::write(at, &view, 92, (1, 1), profile, 300.0, 2, &AtomicI32::new(0)).unwrap();
        let Some((space, index)) = says else { return };
        let mut exif = b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x87\x69\0\x04\0\0\0\x01\0\0\0\x1A\0\0\0\0".to_vec();
        exif.extend(b"\0\x02\xA0\x01\0\x03\0\0\0\x01");
        exif.extend(space.to_be_bytes());
        exif.extend(b"\0\0\xA0\x05\0\x04\0\0\0\x01\0\0\0\x38\0\0\0\0\0\x01\0\x01\0\x02\0\0\0\x04");
        exif.extend(index);
        exif.extend([0; 4]);
        let file = std::fs::read(at).unwrap();
        let all = [&file[..2], &[0xFF, 0xE1], &(exif.len() as u16 + 2).to_be_bytes(), &exif, &file[2..]].concat();
        std::fs::write(at, all).unwrap();
    }

    /// The window (none on the screen) draws a photo that only EXIF says is in
    /// Adobe RGB as it draws one with the profile, from its first frame on.
    #[test]
    fn adobe_rgb_that_only_exif_tells_of() {
        let dir = pictures("adobe", &[]);
        let r03 = Some((0xFFFF, b"R03\0"));
        photo(&dir.join("exif.jpg"), 800, 500, r03, None);
        photo(&dir.join("profile.jpg"), 800, 500, r03, Some(&PROFILE));
        photo(&dir.join("srgb.jpg"), 800, 500, Some((0xFFFF, b"R98\0")), None);
        photo(&dir.join("none.jpg"), 800, 500, None, None);
        let canvas = |v: &Viewer| {
            let (c, w) = v.app(|a| (a.layout.canvas, a.buf.as_ref().unwrap().w as usize));
            v.win.seen(|s| {
                let px = s.shown.as_ref().expect("a frame shown");
                let rows = (c.y..c.y + c.h).flat_map(|y| px[(y as usize * w + c.x as usize) * 4..][..c.w as usize * 4].chunks_exact(4));
                rows.flat_map(|p| [p[2], p[1], p[0]]).collect::<Vec<u8>>()
            })
        };
        let seen = ["exif.jpg", "profile.jpg", "srgb.jpg", "none.jpg"].map(|name| {
            let first_drawn = || {
                let end = Instant::now() + Duration::from_secs(20);
                while !with_app(|a| a.first.as_ref().is_some_and(|f| f.ready())).unwrap() {
                    assert!(Instant::now() < end, "no first frame");
                    std::thread::sleep(Duration::from_millis(1));
                }
            };
            let v = Viewer::show(dir.join(name), (900, 641), true, first_drawn);
            assert!(v.app(|a| a.first_adopted), "{name}");
            let first = canvas(&v);
            v.until_shown(name);
            assert!(canvas(&v) == first, "{name}: the colours changed after the first frame");
            // (And the numbers under the mouse.)
            let numbers = v.app(|a| a.screen().map(|s| s.pixel([200, 100, 50])));
            assert_eq!(numbers, matches!(name, "exif.jpg" | "profile.jpg").then_some([227, 100, 42]), "{name}");
            drop(v);
            first
        });
        assert!(seen[0] == seen[1] && seen[2] == seen[3]);
        let apart = seen[0].iter().zip(&seen[2]).filter(|(a, b)| a.abs_diff(**b) > 4).count();
        assert!(apart > seen[0].len() / 4, "{apart} of {}: the colours are stronger", seen[0].len());

        let end = Instant::now() + Duration::from_secs(20);
        // A preview that 1.1.0 kept of it shows it too pale: it isn't shown, ours is.
        let long = |p: &Path| dfv_engine::paths::long_path(p);
        for (name, ours) in [("exif.jpg", true), ("srgb.jpg", false), ("none.jpg", false)] {
            let path = dir.join(name);
            let old = previews::cache_path(&path).unwrap();
            // (On a full PC the window took long enough to keep one of its own.)
            if let Some(own) = previews::kept(&path) {
                std::fs::remove_file(long(&own)).unwrap();
            }
            assert_eq!(previews::kept(&path), None);
            previews::store(&old, &[90; 30 * 20 * 3], 30, 20).unwrap();
            assert_eq!(previews::kept(&path), (!ours).then(|| old.clone()), "{name}");
            let store = Store::open(&path, Budget::now()).unwrap();
            let new = previews::path_for(store.header()).unwrap();
            assert_eq!(new != old, ours, "{name}");
            previews::store(&new, &[90; 30 * 20 * 3], 30, 20).unwrap();
            assert_eq!(previews::kept(&path), Some(new.clone()), "{name}");
            for p in [&old, &new] {
                let _ = std::fs::remove_file(long(p));
            }
        }
        // One too big for the memory there is, which the window holds reduced: the same.
        let big = dir.join("big.jpg");
        photo(&big, 64, 48, r03, None);
        let mut file = std::fs::read(&big).unwrap();
        let size = file.windows(9).position(|w| w[..2] == [0xFF, 0xC0] && w[5..] == [0, 48, 0, 64]).unwrap() + 5;
        file[size..size + 4].copy_from_slice(&[0x40, 0, 0x40, 0]);
        std::fs::write(&big, file).unwrap();
        assert!(Store::open(&big, Budget { ram: 600 << 20, workers: 1 }).is_err(), "16384 x 16384 in 600 MB");
        let old = previews::cache_path(&big).unwrap();
        previews::store(&old, &[90; 30 * 20 * 3], 30, 20).unwrap();
        assert!(adobe_rgb::is_of_file(&big) && previews::kept(&big).is_none());
        let _ = std::fs::remove_file(long(&old));
        // (The last picture's threads may still have it.)
        while std::fs::remove_dir_all(&dir).is_err() {
            assert!(Instant::now() < end, "something still has {} open", dir.display());
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
