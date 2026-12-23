//! Part of the engine, for `../unix_memory.rs`, `../clib.rs` and
//! `../cxx_probe.rs`: see `Cargo.toml`.

#![allow(dead_code)]

#[path = "../../src/budget.rs"]
pub mod budget;
#[path = "../../src/clib/mod.rs"]
pub mod clib;
#[path = "../../src/error.rs"]
pub mod error;
#[path = "../../src/first_look.rs"]
pub mod first_look;
#[path = "../../src/tiff/ifd.rs"]
pub mod ifd;
#[path = "../../src/mapped.rs"]
pub mod mapped;
#[path = "../../src/messages.rs"]
pub mod messages;
#[path = "../../src/paths.rs"]
pub mod paths;
#[path = "../../src/py_printable.rs"]
mod py_printable;
#[path = "../../src/reduced.rs"]
pub mod reduced;
#[path = "../../src/room.rs"]
mod room;
#[path = "../../src/sink.rs"]
pub mod sink;
#[path = "../../src/sys/mod.rs"]
pub mod sys;
#[path = "../../src/export/target.rs"]
pub mod target;
#[path = "../../src/text.rs"]
pub mod text;
#[path = "../../src/work.rs"]
pub mod work;

#[path = "../../src/jpeg"]
pub mod jpeg {
    pub mod turbo;
}

pub use error::{Error, ErrorKind};
pub use sink::{Frame, RowSink, RowsMut};

// As in the engine's lib.rs.
pub const MAX_LEVELS: u32 = 7;
pub const RAM_SHARE: f64 = 0.6;
pub const WORK_SHARE: f64 = 0.5;

// What `budget.rs`, `reduced.rs`, `room.rs`, `sink.rs` and `work.rs` name of the rest of the engine.

pub mod sniff {
    pub(crate) fn read_up_to(_: &mut std::fs::File, _: usize, _: &std::path::Path) -> Result<Vec<u8>, crate::Error> {
        Err(crate::Error::internal("no sniffing in here"))
    }
}

pub mod store {
    use crate::Error;
    use std::path::PathBuf;

    pub(crate) trait Fill: Send + Sync {
        fn fill(&self, rows: &mut [u8], stride: usize, y0: u32, y1: u32) -> Result<(), Error>;
    }

    pub(crate) enum Plan {
        Bands { fill: Box<dyn Fill> },
        View { view: Box<dyn Fill> },
        Whole,
    }

    pub struct Header {
        pub path: PathBuf,
        pub file: PathBuf,
        pub kind: (),
        pub band_h: u32,
        pub size: (u32, u32),
    }

    impl Header {
        pub fn stored_size(&self) -> (u32, u32) {
            self.size
        }
    }

    pub struct Status;

    impl Status {
        pub fn band_h(&self) -> u32 {
            128
        }
        pub fn band_done(&self, _band: usize) -> bool {
            true
        }
    }
}

mod planner {
    use crate::store::{Header, Plan};

    pub(crate) fn plan(_: &std::path::Path, _: Option<()>, _: crate::budget::Budget) -> Result<(Header, Plan), crate::Error> {
        Err(crate::Error::internal("no planner in here"))
    }
}
