//! The crop box, the panel and what else 1.1.0's window has and this one
//! lacks (PHASE6_DESIGN 4.4), each in a file of its own. `crop` puts them into
//! the window as one tool, `slot` says what a tool is.

#[allow(dead_code)] // (until B2)
pub mod batch;
pub mod close;
pub mod crop;
pub mod cropbox;
pub mod dialog;
pub mod model;
pub mod options;
pub mod overlay;
pub mod pages;
pub mod panel;
#[allow(dead_code)] // (until V14)
pub mod player;
pub mod preview;
pub mod save;
#[allow(dead_code)] // (all that a tool can want: some only V14 and B2 will)
pub mod slot;
#[cfg(test)]
pub mod slot_tests;
pub mod words;
