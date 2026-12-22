//! PDF, a picture a page, each page as big as the picture at its ppi: item W3
//! fills this in. F15 makes one of many files with it.

use super::{not_yet, Out, Page};
use crate::export::Refusal;

/// W3 turns this on.
pub const READY: bool = false;

/// A document of one page.
pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let mut document = Document::begin(out)?;
    document.page(page)?;
    document.finish()
}

/// A document written page by page, so that only one picture is held at a time.
pub struct Document<'a> {
    out: &'a mut dyn Out,
}

impl<'a> Document<'a> {
    pub fn begin(out: &'a mut dyn Out) -> Result<Document<'a>, Refusal> {
        Ok(Document { out })
    }

    /// Add a page: as a JPEG of `page.quality`, or exact with `page.lossless`.
    pub fn page(&mut self, page: &Page) -> Result<(), Refusal> {
        let _ = (page, &mut self.out);
        Err(not_yet("pdf"))
    }

    /// Add a page that is a JPEG file already, its bytes as they are;
    /// `width` x `height` pixels.
    pub fn jpeg(&mut self, jpeg: &[u8], width: u32, height: u32, ppi: f64) -> Result<(), Refusal> {
        let _ = (jpeg, width, height, ppi);
        Err(not_yet("pdf"))
    }

    /// The list of pages and the table that ends the file.
    pub fn finish(self) -> Result<(), Refusal> {
        Err(not_yet("pdf"))
    }
}
