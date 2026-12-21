//! An uncompressed 8-bit RGB TIFF shown straight from its mapping
//! (PHASE4_DESIGN 6.1, `Plan::View`).
//!
//! When the raw path's conditions hold (`tiff_plan`: one run of plain
//! numbers) and the samples are already the frame's (8-bit RGB, chunky,
//! orientation 1, no alpha, no stretch: `Convert::plain`), the file is mapped
//! read-only and level 0 *is* the mapping: `Store::frame` gives a `Frame`
//! over it (`Frame::view`) whose rows are `offset + y * w * 3`. No copy, no
//! fresh pages; the load marks every band done at once. A load into any
//! other sink (an export, a frame of its own) copies the rows from the
//! mapping band by band (`Fill`), the bytes the raw path reads.

use std::ptr::NonNull;
use std::sync::Arc;

use crate::error::Error;
use crate::mapped::Mapped;
use crate::sink::Frame;
use crate::store::Fill;

/// The picture's rows in a read-only mapping of its file.
pub(crate) struct View {
    data: Arc<Mapped>,
    /// Where row 0 starts in the file.
    offset: usize,
    width: u32,
    height: u32,
}

impl View {
    /// `data` (mapped, not read: `Mapped::open_view`) holds `w * h * 3`
    /// bytes of RGB from `offset`; None otherwise.
    pub(crate) fn new(data: Mapped, offset: u64, width: u32, height: u32) -> Option<View> {
        let need = (width as u128 * height as u128 * 3).checked_add(offset as u128)?;
        if !data.is_mapped() || need > data.len() as u128 || width == 0 || height == 0 {
            return None;
        }
        Some(View { data: Arc::new(data), offset: offset as usize, width, height })
    }

    /// The first byte of row 0.
    pub(crate) fn ptr(&self) -> *const u8 {
        self.data[self.offset..].as_ptr()
    }

    /// Level 0 as a frame over the mapping, which it keeps mapped (and the
    /// file open) for as long as it lives.
    pub(crate) fn frame(&self) -> Result<Frame, Error> {
        let ptr = NonNull::new(self.ptr() as *mut u8).ok_or_else(|| Error::internal("a mapping at address 0"))?;
        // SAFETY: `new` checked that the mapping holds w * h * 3 bytes from
        // `ptr`; the Arc keeps it mapped while the frame lives, and the file
        // is open with read sharing only (`Mapped::open_view`), so the bytes
        // don't change; `Frame::view` never writes them.
        unsafe { Frame::view(ptr, self.width, self.height, Box::new(self.data.clone())) }
    }
}

impl Fill for View {
    fn fill(&self, rows: &mut [u8], stride: usize, y0: u32, y1: u32) -> Result<(), Error> {
        let row = self.width as usize * 3;
        let src = &self.data[self.offset + y0 as usize * row..self.offset + y1 as usize * row];
        if stride == row {
            rows[..src.len()].copy_from_slice(src);
        } else {
            for (i, s) in src.chunks_exact(row).enumerate() {
                rows[i * stride..i * stride + row].copy_from_slice(s);
            }
        }
        Ok(())
    }
}
