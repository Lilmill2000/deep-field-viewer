use std::fmt;

use filtra_kernels::{Source, Target};

/// Premultiplied RGBA8 pixels borrowed from elsewhere, stored row by row.
pub struct PixmapMut<'a> {
    width: u32,
    height: u32,
    data: &'a mut [u8],
}

impl<'a> PixmapMut<'a> {
    /// Borrows premultiplied RGBA8 data as a pixmap.
    ///
    /// Panics if its length doesn't match.
    pub fn from_data(data: &'a mut [u8], width: u32, height: u32) -> Self {
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4));
        assert_eq!(
            Some(data.len()),
            len,
            "the data length doesn't match the size"
        );

        Self {
            width,
            height,
            data,
        }
    }

    pub(crate) fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub(super) fn source(&self) -> Source<'_> {
        Source::new(self.data, self.width, self.height, 0, 0)
    }

    pub(super) fn target(&mut self) -> Target<'_> {
        Target::new(self.data, self.width, self.height, 0, 0)
    }
}

impl fmt::Debug for PixmapMut<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PixmapMut")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}
