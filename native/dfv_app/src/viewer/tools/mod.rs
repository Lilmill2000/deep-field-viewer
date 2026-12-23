//! The crop box, the panel and what else 1.1.0's window has and this one
//! lacks (PHASE6_DESIGN 4.4), each in a file of its own. Item V12 puts them
//! into the window; until then only their tests use them.
#![allow(dead_code)] // (until V12)

pub mod batch;
pub mod close;
pub mod cropbox;
pub mod dialog;
pub mod model;
pub mod options;
pub mod overlay;
pub mod pages;
pub mod panel;
pub mod player;
pub mod preview;
pub mod save;
pub mod slot;
#[cfg(test)]
pub mod slot_tests;
pub mod words;
