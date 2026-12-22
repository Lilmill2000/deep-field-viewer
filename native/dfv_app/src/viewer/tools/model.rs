//! What the panel knows, without a control or a window: sizes, resolution,
//! print shapes, the read-outs, the names offered (deep_field_viewer.py
//! 2289-2497). Item V7 fills this in.

use super::cropbox::CropBox;
use crate::viewer::ui::style::Role;

/// The three ways to say how big the output is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Inches and pixels per inch.
    #[default]
    Print,
    /// Pixels.
    Screen,
    /// Any shape, at a scale.
    Free,
}

/// The panel's settings, as its controls show them.
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub mode: Mode,
    /// Inches.
    pub print: (f64, f64),
    /// None: the crop's own pixels ("Native").
    pub ppi: Option<f64>,
    pub screen: (u32, u32),
    /// Percent.
    pub scale: f64,
    /// Off: the whole picture is exported as it is.
    pub cropping: bool,
    /// A save key (`export::formats::save`).
    pub format: &'static str,
    pub quality: u8,
    pub lossless: bool,
    pub srgb: bool,
    pub linear: bool,
    pub thirds: bool,
    pub safe: bool,
}

/// What an export now would make.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Output {
    pub width: u32,
    pub height: u32,
    /// None: the picture's own.
    pub ppi: Option<f64>,
}

/// The lines under the sizes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReadOut {
    pub crop: String,
    pub size: String,
    pub note: String,
    pub colour: Role,
}

impl Model {
    /// The output for this box, or the words that say why there is none.
    pub fn output(&self, crop: &CropBox) -> Result<Output, String> {
        let _ = crop;
        Err(String::new())
    }

    /// `crop`: None when the whole picture is exported. `picture`: its size.
    pub fn read_out(&self, crop: Option<&CropBox>, picture: (u32, u32)) -> ReadOut {
        let _ = (crop, picture);
        ReadOut::default()
    }

    /// The name offered for the export of `file`, without its folder.
    pub fn name(&self, file: &str, crop: Option<&CropBox>) -> String {
        let _ = crop;
        file.to_string()
    }
}
