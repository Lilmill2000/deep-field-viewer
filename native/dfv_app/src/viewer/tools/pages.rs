//! The pages of a file that holds several pictures, a TIFF or a PDF: "Page 2 of 5"
//! and what leads from one to another. There is no tool in the window for it:
//! `App::turn_page` is asked by the keys (Ctrl or Shift with PgUp and PgDn, Ctrl
//! with Home and End) and by the arrows beside the count, in the status bar and in
//! the full-screen bar. What a kind of file has to give is in PHASE6_DESIGN 4.4.

use std::path::PathBuf;

use dfv_engine::export::anim;
use dfv_engine::how::Count;
use dfv_engine::{Header, Store};

/// Which page is shown (from 0), of how many.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pages {
    pub page: u32,
    pub of: Count,
}

/// To another page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    Back,
    On,
    First,
    Last,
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

    /// The page `turn` leads to; None: it is this one, or nobody knows it yet.
    /// (The last page has no next: only PgDn goes on to another file.)
    pub fn turn(&self, turn: Turn) -> Option<u32> {
        let last = self.of.pages - 1;
        match turn {
            Turn::Back => self.page.checked_sub(1),
            Turn::On => (self.page < last).then_some(self.page + 1),
            Turn::First => (self.page > 0).then_some(0),
            Turn::Last => (self.page < last && !self.of.more).then_some(last),
        }
    }
}

/// Whether all pictures of a file that has several are saved in the format `key`, or
/// one. None: it has one.
pub fn saved(store: &Store, key: &str) -> Option<String> {
    let h = store.header();
    if h.moves {
        let all = anim::takes(key);
        let one = if h.still_shown() { "Only the still picture beside the animation is saved." } else { "Only the animation's first frame is saved." };
        return Some(if all { "All frames of the animation are saved." } else { one }.into());
    }
    let p = Pages::in_file(h, store.pages())?;
    Some(format!("Only this page ({} of {}) is saved.", p.page + 1, p.of))
}

/// Behind the words for a file that is saved: that it holds one picture of several.
pub fn one_saved(store: &Store) -> String {
    let h = store.header();
    let page = |p: Pages| format!("  \u{b7}  page {} of {}", p.page + 1, p.of);
    match h.moves {
        true if h.still_shown() => "  \u{b7}  only the still picture".into(),
        true => "  \u{b7}  only the first frame".into(),
        false => Pages::in_file(h, store.pages()).map_or_else(String::new, page),
    }
}

/// The picture's file, as a save of the page shown is named after it: "scan_page2.tif",
/// so that each page has a name of its own, and none the file's.
pub fn name(store: &Store) -> PathBuf {
    let h = store.header();
    let Some(p) = Pages::in_file(h, store.pages()) else { return h.path.clone() };
    let mut name = h.path.file_stem().unwrap_or_default().to_os_string();
    name.push(format!("_page{}", p.page + 1));
    if let Some(ext) = h.path.extension() {
        name.push(".");
        name.push(ext);
    }
    h.path.with_file_name(name)
}

#[cfg(test)]
pub(in crate::viewer) mod tests;
