//! Deep Field Viewer's native decode engine (Phase 1 of docs/SPEED_PLAN.md;
//! the design is docs/PHASE1_DESIGN.md). It opens a picture file and decodes
//! it into a frame, as the Python engine in `imaging.py` does.
//!
//! The modules come task by task (design section 9).

pub mod anim;
pub mod avif;
pub(crate) mod big;
pub mod budget;
pub mod clib;
pub mod colour;
pub mod drives;
pub mod error;
pub mod export;
pub mod fax;
pub mod first_look;
pub mod fit;
pub mod fits;
pub mod foreign;
pub mod how;
pub mod isobmff;
pub mod jls;
pub mod jpeg;
pub mod jxl;
pub mod kinds;
pub mod lent;
pub mod mapped;
pub mod messages;
pub mod meta;
pub mod named;
pub mod paths;
pub mod pdf;
pub mod planner;
pub mod png;
mod py_printable;
pub mod rare;
pub mod raw;
pub mod raw_preview;
pub mod reduced;
pub mod rich;
mod room;
pub mod sink;
pub mod sizeless;
pub mod small;
pub mod sniff;
pub mod store;
pub mod svg;
pub mod sys;
pub mod text;
pub mod tiff;
pub mod work;

#[cfg(test)]
#[path = "../tests/common/tries.rs"]
mod tries;

pub use budget::{available_ram, worker_count, Budget};
pub use error::{plain_words, Doing, Error, ErrorKind};
pub use how::{Decodes, How};
pub use sink::{Frame, RowSink, RowsMut};
pub use sniff::{identify, sniff, Kind};
pub use reduced::RegionReader;
pub use room::filled as zeros;
pub use store::{Coarse, Header, Look, Opaque, Outcome, Status, Store};

/// Rows per band; also 2**MAX_LEVELS (imaging.py:159).
pub const BAND: u32 = 128;
/// Deepest zoom level the viewer builds (imaging.py:160).
pub const MAX_LEVELS: u32 = 7;
/// Share of free RAM a picture may take (imaging.py:161).
pub const RAM_SHARE: f64 = 0.6;
/// Share of free RAM decode work may take (imaging.py:162).
pub const WORK_SHARE: f64 = 0.5;
/// Colour under transparent pixels (formats.py:260).
pub const PAGE: [u8; 3] = [255, 255, 255];
/// The highest resolution kept, in pixels per inch: a pixel per nanometre
/// (imaging.py:165).
pub const PPI_MAX: f64 = 25_400_000.0;

/// `imaging.sane_ppi`: a resolution read from a file, or None when it is a
/// number no format could record (imaging.py:284-290).
pub fn sane_ppi(ppi: f64) -> Option<f64> {
    if (1.0..=PPI_MAX).contains(&ppi) {
        Some(ppi)
    } else {
        None
    }
}

/// As `dfv_app` has it: Linux and macOS never refuse memory by themselves.
#[cfg(all(test, unix))]
#[global_allocator]
static ALLOC: sys::alloc::Alloc = sys::alloc::Alloc;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn band_is_two_to_the_max_levels() {
        assert_eq!(BAND, 1 << MAX_LEVELS);
    }

    #[test]
    fn constants_match_the_python_engine() {
        assert_eq!(BAND, 128);
        assert_eq!(MAX_LEVELS, 7);
        assert_eq!(RAM_SHARE, 0.6);
        assert_eq!(WORK_SHARE, 0.5);
        assert_eq!(PAGE, [255, 255, 255]);
        assert_eq!(PPI_MAX, 25_400_000.0);
    }

    #[test]
    fn sane_ppi_like_python() {
        assert_eq!(sane_ppi(1.0), Some(1.0));
        assert_eq!(sane_ppi(0.999), None);
        assert_eq!(sane_ppi(300.0), Some(300.0));
        assert_eq!(sane_ppi(25_400_000.0), Some(25_400_000.0));
        assert_eq!(sane_ppi(25_400_000.5), None);
        assert_eq!(sane_ppi(f64::NAN), None);
    }
}
