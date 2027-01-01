//! DCX, the pages of a fax: PCX files behind a list of where each begins. The
//! first is shown, or the one asked for. (Pillow, whose `DcxImagePlugin` this
//! is, takes the colours of a 256-colour page from the end of the whole file:
//! GATE1 1.4 item 44.)

use std::path::Path;

use super::super::{pcx, Read};
use super::rows::le32;
use crate::budget::Budget;
use crate::how;
use crate::small::{said, Refused};

pub const READY: bool = true;
/// The list ends with a 0, or here.
const MOST: usize = 1024;

pub fn read(file: &Path, data: &[u8], budget: Budget) -> Read {
    let places: Vec<usize> = (1..=MOST).map_while(|i| le32(data, 4 * i).filter(|&at| at > 0)).collect();
    if places.is_empty() {
        return Err(said("it has no pages"));
    }
    let (asked, pages) = (how::asked().page, places.len() as u32);
    let Some(&at) = places.get(asked as usize) else { return Err(Refused::Error(how::no_such_page(asked, pages))) };
    let end = places.iter().copied().filter(|&p| p > at).min().unwrap_or(data.len()).min(data.len());
    let page = data.get(at..end).filter(|p| p.first() == Some(&10));
    let mut got = pcx::read(file, page.ok_or_else(|| said("there is no page where it says"))?, budget)?;
    (got.kind, got.via, got.pages) = (None, None, pages);
    Ok(got)
}
