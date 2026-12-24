//! Photo CD (.pcd): Pillow's `PcdImagePlugin` and `PcdDecode.c`: the picture of
//! 768 x 512 ("Base") that every one holds as it is, turned as the file says (by
//! half a turn too, which Pillow leaves out: GATE1 1.4 item 50).

use std::path::Path;

use super::super::Read;
use super::rows::{steps, Page};
use crate::budget::Budget;

pub const READY: bool = true;

const W: usize = 768;
const H: usize = 512;
const SECTOR: usize = 2048;
/// Where the picture begins. Every two rows are 768 greys each, then 384 of each
/// of the two colour differences.
const BASE: usize = 96 * SECTOR;

pub fn read(_file: &Path, data: &[u8], budget: Budget) -> Read {
    let turn = data.get(SECTOR + 1538).map_or(0, |b| b & 3);
    let (w, h) = if turn % 2 == 1 { (H, W) } else { (W, H) };
    let page = Page::new(w, h, 3, budget, "Photo CD", data.len(), (BASE + W * H * 3 / 2) as u128)?;
    // Kodak's numbers for YCC to RGB, as Pillow's tables hold them.
    let light = steps(1.3584, 0.0);
    let (blue, green_b) = (steps(2.2179, 156.0), steps(-0.194 * 2.2179, 156.0));
    let (red, green_r) = (steps(1.8215, 137.0), steps(-0.509 * 1.8215, 137.0));
    page.rows(budget, &|row, out| {
        for (column, px) in out.chunks_exact_mut(3).enumerate() {
            // (A turn of 1 is a quarter to the left.)
            let (x, y) = match turn {
                0 => (column, row),
                1 => (W - 1 - row, column),
                2 => (W - 1 - column, H - 1 - row),
                _ => (row, H - 1 - column),
            };
            let pair = &data[BASE + y / 2 * W * 3..];
            let (l, b, r) = (light[pair[y % 2 * W + x] as usize], pair[2 * W + x / 2] as usize, pair[2 * W + W / 2 + x / 2] as usize);
            px.copy_from_slice(&[l + red[r], l + green_b[b] + green_r[r], l + blue[b]].map(|v| v.clamp(0, 255) as u8));
        }
        true
    })
}
