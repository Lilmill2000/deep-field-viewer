//! DFV CHANGE (new file, P6-N3b): the transforms of a lossless picture that took longest,
//! by the instructions of `simd`: the bytes of `reverse_transform`'s own.

use super::simd::{B, H};

#[inline(always)]
fn pixel(p: &[u8; 4]) -> B {
    B::of(u32::from_le_bytes(*p).into(), 0)
}

#[inline(always)]
fn put(p: &mut [u8; 4], v: B) {
    *p = (B::low(v) as u32).to_le_bytes();
}

/// The pixels from `at` to `end` (places of bytes), and those above, above and to the left,
/// and above and to the right of each; and the one before.
#[inline(always)]
#[allow(clippy::type_complexity)]
fn around(data: &mut [u8], at: usize, end: usize, width: usize) -> (&mut [[u8; 4]], [&[[u8; 4]]; 3], B) {
    let (old, now) = data[..end].split_at_mut(at);
    let left = pixel(old.last_chunk().unwrap());
    let above = |to: usize| &old[at - width * 4 + to - 4..].as_chunks().0[..(end - at) / 4];
    // (The one above and to the right of a row's last pixel is the row's first.)
    (now.as_chunks_mut().0, [above(4), above(0), above(8)], left)
}

/// `apply_predictor_transform_10`: the mean of two means, each rounded down.
pub(crate) fn mean_of_four(data: &mut [u8], at: usize, end: usize, width: usize) {
    let (now, [top, top_left, top_right], mut left) = around(data, at, end, width);
    let mean = |a: B, b: B| B::sub(B::avg(a, b), B::and(B::xor(a, b), B::splat(1)));
    for (((p, t), tl), tr) in now.iter_mut().zip(top).zip(top_left).zip(top_right) {
        let above = mean(pixel(t), pixel(tr));
        left = B::add(pixel(p), mean(mean(left, pixel(tl)), above));
        put(p, left);
    }
}

/// `apply_predictor_transform_11`: the pixel to the left, or the one above.
pub(crate) fn select(data: &mut [u8], at: usize, end: usize, width: usize) {
    let (now, [top, top_left, _], mut left) = around(data, at, end, width);
    for ((p, t), tl) in now.iter_mut().zip(top).zip(top_left) {
        let (t, tl) = (pixel(t), pixel(tl));
        // Which of the two lies nearer to left + top - top left.
        let is_left = B::gt32(B::apart4(left, tl), B::apart4(t, tl));
        left = B::add(pixel(p), B::xor(B::and(left, is_left), B::without(t, is_left)));
        put(p, left);
    }
}

/// A row's part under one `transform` of `apply_color_transform`. Gives how many of its bytes are done.
pub(crate) fn colours(row: &mut [u8], transform: [u8; 4]) -> usize {
    let [red_to_blue, green_to_blue, green_to_red, _] = transform.map(|t| u64::from((i16::from(t as i8) << 3) as u16));
    let twice = |v: u64| H::of(v | v << 32, v | v << 32);
    let by_green = twice(green_to_red | green_to_blue << 16);
    let by_red = twice(red_to_blue);
    let keep = B::of(0xff00_ff00_ff00_ff00, 0xff00_ff00_ff00_ff00);
    let (four, _) = row.as_chunks_mut::<16>();
    for p in four.iter_mut() {
        let v = B::load(p);
        // Green times 256, in both halves of a pixel; and what it adds to red and to blue.
        let green = B::and(v, B::splat32(0xff00));
        let green = B::xor(green, B::up16(green));
        let to = B::add(v, H::bytes(H::mulhi(B::numbers(green), by_green)));
        // Red times 256, and what it adds to blue.
        let to = B::add(to, B::up16(H::bytes(H::mulhi(B::numbers(B::up8(to)), by_red))));
        B::put(p, B::xor(B::and(v, keep), B::without(to, keep)));
    }
    four.len() * 16
}
