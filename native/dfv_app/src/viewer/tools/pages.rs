//! The pages of a TIFF or a PDF: keys to turn them and the count beside the
//! name. Item V15 fills this in.

use std::path::PathBuf;

use dfv_engine::how::Count;
use dfv_engine::Header;

use super::slot::{Showing, Tool};
use crate::viewer::opener::Opener;

/// Which page is shown (from 0), of how many.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pages {
    pub page: u32,
    pub of: Count,
}

impl Pages {
    /// None for a file with a single picture. `of`: `Store::pages`, which may
    /// still grow (`Opener::load` counts them to the end).
    pub fn in_file(h: &Header, of: Count) -> Option<Pages> {
        (of.pages > 1).then_some(Pages { page: h.asked.page, of })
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
        let of = |pages, more| Count { pages, more };
        assert_eq!((h.pages, Pages::in_file(&h, of(1, false))), (1, None));
        h.asked.page = 1;
        assert_eq!(Pages::in_file(&h, of(12, false)).unwrap().words(), "Page 2 of 12");
        assert_eq!(Pages::in_file(&h, of(12, true)).unwrap().words(), "Page 2 of 12 or more");
    }
}
