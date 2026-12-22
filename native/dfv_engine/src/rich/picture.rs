//! A picture on the rich road. Item E2 adds what its resizer and the writers
//! need of it.

/// The samples, `Picture::channels` of them a pixel, rows packed.
#[derive(Clone, Debug, PartialEq)]
pub enum Samples {
    U8(Vec<u8>),
    U16(Vec<u16>),
    /// 1.0 is white; brighter is allowed.
    F32(Vec<f32>),
}

/// RGB or RGBA, upright. The colours are not multiplied by the transparency.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// The fourth sample of each pixel is its opacity.
    pub alpha: bool,
    pub samples: Samples,
}

impl Picture {
    /// Samples a pixel: 3 or 4.
    pub fn channels(&self) -> usize {
        3 + self.alpha as usize
    }

    /// Bits a sample: 8, 16 or 32 (float).
    pub fn bits(&self) -> u8 {
        match self.samples {
            Samples::U8(_) => 8,
            Samples::U16(_) => 16,
            Samples::F32(_) => 32,
        }
    }
}
