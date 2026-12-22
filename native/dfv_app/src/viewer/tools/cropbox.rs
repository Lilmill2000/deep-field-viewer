//! The crop box's geometry, `imaging.CropBox` number for number (imaging.py
//! 2020-2210): item V4 fills this in. (`export::geometry` has `is_level`,
//! `box_extent` and `axis_crop_pixels` already.)

/// A rectangle turned to any angle, kept inside the picture: of a fixed shape,
/// or free, and then `aspect` follows the shape it has.
#[derive(Clone, Debug, PartialEq)]
pub struct CropBox {
    /// The picture's size.
    pub sw: f64,
    pub sh: f64,
    /// The box's middle and size, in the picture's pixels.
    pub cx: f64,
    pub cy: f64,
    pub w: f64,
    pub h: f64,
    /// Width over height.
    pub aspect: f64,
    pub free: bool,
    /// Degrees, clockwise.
    pub angle: f64,
}

impl CropBox {
    /// The largest box of this shape in the middle of the picture; None: free,
    /// the whole picture.
    pub fn new(sw: u32, sh: u32, aspect: Option<f64>) -> CropBox {
        let (sw, sh) = (sw as f64, sh as f64);
        let (cx, cy) = (sw / 2.0, sh / 2.0);
        CropBox { sw, sh, cx, cy, w: sw, h: sh, aspect: aspect.unwrap_or(sw / sh), free: aspect.is_none(), angle: 0.0 }
    }

    /// The box as an export takes it (`export::Request::box_`).
    pub fn as_tuple(&self) -> [f64; 4] {
        [self.cx, self.cy, self.w, self.h]
    }
}
