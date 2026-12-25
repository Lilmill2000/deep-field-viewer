//! ANI, the moving pointers of Windows: a RIFF file of whole icons or pointers
//! (.ico, .cur). The one that is shown first is read, as such a file is
//! (`icon.rs`), the best picture in it.

use std::path::Path;

use super::super::icon;
use super::super::legacy::rows::le32;
use super::super::{Got, Read};
use crate::budget::Budget;
use crate::small::{said, Refused};
use crate::sniff::{sniff, Kind};

pub fn is(head: &[u8]) -> bool {
    head.starts_with(b"RIFF") && head.get(8..12) == Some(b"ACON")
}

/// The parts of a RIFF list, with their names.
fn parts(mut data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let (name, len) = (data.get(..4)?, le32(data, 4)?);
        let body = &data[8..data.len().min(8 + len)];
        data = data.get(8 + len.next_multiple_of(2)..).unwrap_or(&[]);
        Some((name, body))
    })
}

pub fn read(file: &Path, data: &[u8], budget: Budget) -> Read {
    let (mut flags, mut first, mut icons) = (1, 0, None);
    for (name, body) in parts(&data[12..]) {
        match name {
            b"anih" => flags = le32(body, 32).unwrap_or(1),
            b"seq " => first = le32(body, 0).unwrap_or(0),
            b"LIST" => icons = icons.or(body.strip_prefix(b"fram")),
            _ => {}
        }
    }
    if flags & 1 == 0 {
        return Err(said("its pictures are plain bitmaps, which aren't read"));
    }
    let icon = parts(icons.unwrap_or(&[])).filter(|p| p.0 == b"icon").nth(first).ok_or_else(|| said("its first pointer is missing"))?.1;
    if !matches!(sniff(icon, ".ico"), Some(Kind::Ico | Kind::Cur)) {
        return Err(said("its first pointer is no icon"));
    }
    // As `rare::plan` has the readers of an icon.
    let read = match icon::read(icon, budget) {
        Err(Refused::Said(_) | Refused::Unidentified) => {
            crate::work::next_reader();
            icon::read_pillow(file, icon, budget)
        }
        read => read,
    };
    read.map(|got| Got { kind: None, ..got })
}
