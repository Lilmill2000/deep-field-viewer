//! OpenEXR (`super`): the blocks of rows, or the tiles, that hold the rows asked
//! for, found by the file's table of them.

use super::cut::{found, take, Size};
use super::{Found, Source};
use crate::rare::{exr, le32};
use crate::store::Order;

pub(super) fn find(from: &Source) -> Option<Found> {
    let lies = exr::lies(&from.data)?;
    from.wants(lies.width, lies.height).then_some(())?;
    let data = from.data.clone();
    // (A file's blocks as packed, two of them, unpacked, again two, by channels, and as
    // one array. Measured with a tile of 2 megapixels, noise as ZIP: 7.0 times its
    // samples; not packed 3.1.)
    let size = Size { width: lies.width, height: lies.height, unit: lies.rows, bytes: 7 * lies.pixel };
    let make = move |_: &mut super::At, y0: usize, y1: usize| {
        let (rows, across) = (lies.rows, lies.across);
        let (a, b) = (y0 / rows, y1.div_ceil(rows));
        let n = (b - a) * across;
        let mut file = lies.text(a * rows, b * rows);
        let list = file.len();
        file.resize(list + n * 8, 0);
        for i in 0..n {
            let entry = lies.table() + (a * across + i) * 8;
            let at = u64::from_le_bytes(data.get(entry..entry + 8)?.try_into().ok()?) as usize;
            let head = if lies.tiled() { 16 } else { 4 };
            let len = head + 4 + le32(&data, at.checked_add(head)?)? as usize;
            let to = file.len();
            file[list + i * 8..list + i * 8 + 8].copy_from_slice(&(to as u64).to_le_bytes());
            take(&data, at, len, &mut file)?;
            if lies.tiled() {
                let row = le32(&file, to + 4)?.checked_sub(a as u32)?;
                file[to + 4..to + 8].copy_from_slice(&row.to_le_bytes());
            }
        }
        Some((file, y0 - a * rows))
    };
    found(from, size, Order::Any, &[("imagecodecs", "OpenEXR", |_, d, b| exr::read(d, b, &|| ()))], Box::new(make))
}
