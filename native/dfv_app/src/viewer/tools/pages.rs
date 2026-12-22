//! The pages of a TIFF or a PDF: keys to turn them and the count beside the
//! name. Item V15 fills this in.

/// Which page is shown (from 0), of how many (`Header::pages`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pages {
    pub page: u32,
    pub of: u32,
}
