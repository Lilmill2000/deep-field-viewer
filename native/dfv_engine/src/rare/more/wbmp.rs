//! WBMP, the black and white pictures of the first telephones that had a
//! browser (WAP-237, Wireless Application Environment, "WBMP"): type 0, the only
//! one there is. A bit that is set is white. Nothing in such a file says that it
//! is one, so its name has to.

use super::super::legacy::rows::{indexed, Page, BLACK_WHITE};
use super::super::Read;
use crate::budget::Budget;
use crate::small::said;

const NAME: &str = "WBMP";

/// A number in 7 bits a byte, the highest first, all but the last with the top
/// bit set; and what is behind it.
fn number(from: &[u8]) -> Option<(usize, &[u8])> {
    let n = from.iter().take(5).position(|b| b & 0x80 == 0)?;
    let value = from[..=n].iter().fold(0, |v, b| v << 7 | (b & 0x7F) as usize);
    Some((value, &from[n + 1..]))
}

/// Its width and height, and its rows.
fn head(data: &[u8]) -> Option<(usize, usize, &[u8])> {
    // (The second byte: no headers behind it, as none was ever defined.)
    let (width, rest) = number(data.strip_prefix(&[0, 0])?)?;
    let (height, rest) = number(rest)?;
    (width > 0 && height > 0).then_some((width, height, rest))
}

pub fn is(first: &[u8]) -> bool {
    head(first).is_some()
}

pub fn read(data: &[u8], budget: Budget) -> Read {
    let (width, height, rows) = head(data).ok_or_else(|| said("its head isn't that of a WBMP"))?;
    let line = width.div_ceil(8);
    let page = Page::new(width, height, 3, budget, NAME, rows.len(), line as u128 * height as u128)?;
    let mut got = page.rows(budget, &|y, out| indexed(&rows[y * line..], 1, &BLACK_WHITE, out))?;
    got.bits = Some(1);
    Ok(got)
}
