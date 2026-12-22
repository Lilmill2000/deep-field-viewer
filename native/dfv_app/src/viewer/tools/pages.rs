//! The pages of a TIFF or a PDF: keys to turn them and the count beside the
//! name. Item V15 fills this in.

use std::path::PathBuf;

use dfv_engine::Header;

use super::slot::{Showing, Tool};
use crate::viewer::opener::Opener;

/// Which page is shown (from 0), of how many (`Header::pages`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pages {
    pub page: u32,
    pub of: u32,
}

impl Pages {
    /// None for a file with a single picture.
    pub fn in_file(h: &Header) -> Option<Pages> {
        (h.pages > 1).then_some(Pages { page: h.asked.page, of: h.pages })
    }

    /// The count in the status bar.
    pub fn words(&self) -> String {
        format!("Page {} of {}", self.page + 1, self.of)
    }
}

/// The keys of a picture just shown, if its file has more pages. It goes with
/// the picture.
pub fn of(picture: &Showing) -> Option<Box<dyn Tool>> {
    let _ = picture;
    None
}

/// `Opener::want` for page `page` of the file; None: it can't be had.
pub fn want(opener: &'static Opener, path: PathBuf, page: u32) -> Option<u64> {
    let _ = (opener, path, page);
    None
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use dfv_engine::Kind;

    use super::*;

    #[test]
    fn the_count() {
        let mut h = Header::new(Path::new("scan.tif"), Kind::Tiff);
        assert_eq!((h.pages, Pages::in_file(&h)), (1, None));
        (h.pages, h.asked.page) = (12, 1);
        assert_eq!(Pages::in_file(&h).unwrap().words(), "Page 2 of 12");
    }
}
