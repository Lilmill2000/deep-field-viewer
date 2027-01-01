//! MSP, the Paint of Windows 1 and 2: Pillow's `MspImagePlugin`. A packed row
//! that is too short keeps its place here (Pillow draws the next one behind it),
//! and the header's checksum isn't looked at.

use std::path::Path;

use super::super::Read;
use super::rows::{indexed, le16, Page, BLACK_WHITE};
use crate::budget::Budget;

pub const READY: bool = true;
const HEAD: usize = 32;

pub fn read(_file: &Path, data: &[u8], budget: Budget) -> Read {
    let (w, h) = (le16(data, 4).unwrap_or(0), le16(data, 6).unwrap_or(0));
    let line = w.div_ceil(8);
    // Version 2 is packed: first the length of each row, then the rows.
    let packed = data.starts_with(b"LinS");
    let need = HEAD + h * if packed { 2 } else { line };
    let page = Page::new(w, h, 3, budget, "MSP", data.len(), need as u128)?;
    if !packed {
        return page.rows(budget, &|y, out| indexed(&data[HEAD + y * line..], 1, &BLACK_WHITE, out));
    }
    let mut at = need;
    page.rows_in_order(&mut |y, out| {
        let len = le16(data, HEAD + 2 * y).unwrap_or(0);
        let from = data.get(at..at + len);
        at += len;
        // (No bytes: a white row.)
        let mut row = Vec::with_capacity(line);
        let mut left = from.unwrap_or(&[]);
        while let [n, rest @ ..] = left {
            left = match rest {
                [count, value, after @ ..] if *n == 0 => {
                    row.extend(std::iter::repeat_n(*value, *count as usize));
                    after
                }
                _ => {
                    let (run, after) = rest.split_at((*n as usize).min(rest.len()));
                    row.extend(run);
                    after
                }
            };
        }
        let whole = from.is_some() && (len == 0 || row.len() >= line);
        row.resize(row.len().max(line), 0xFF);
        indexed(&row, 1, &BLACK_WHITE, out) && whole
    })
}
