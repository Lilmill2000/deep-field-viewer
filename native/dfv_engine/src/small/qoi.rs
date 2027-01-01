//! QOI, as Python reads it (`_read_codec("qoi")`, formats.py:711-715, 772-792):
//! imagecodecs' `qoi_info` for the room check, then its `qoi_decode`, which
//! is the reference `qoi.h` (`qoi_decode(data, size, &desc, 0)`): pixels in
//! the file's own channels (3 or 4). A file without QOI's closing bytes
//! (seven zeros and a one, in its last 4,096 bytes) is shown with the
//! `INCOMPLETE` warning; the decoder repeats the last pixel where the data
//! runs out.

use super::{check_room, said, Decoded, Read, Samples};
use crate::budget::Budget;
use crate::messages::INCOMPLETE;

const PIXELS_MAX: u32 = 400_000_000;
const PADDING: [u8; 8] = [0, 0, 0, 0, 0, 0, 0, 1];

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// imagecodecs' `qoi_info` (its checks).
fn head(data: &[u8]) -> Result<(u32, u32, u8), super::Refused> {
    if data.len() < 14 || &data[..4] != b"qoif" {
        return Err(said("invalid QOI header"));
    }
    let (w, h, channels) = (be32(&data[4..]), be32(&data[8..]), data[12]);
    if w == 0 || h == 0 || !(3..=4).contains(&channels) {
        return Err(said("invalid QOI header"));
    }
    Ok((w, h, channels))
}

/// The reference decoder: None where it returns NULL.
pub fn decode(bytes: &[u8]) -> Option<(u32, u32, u8, Vec<u8>)> {
    if bytes.len() < 14 + PADDING.len() || bytes.len() > i32::MAX as usize {
        return None;
    }
    let (magic, w, h, channels, colorspace) = (be32(bytes), be32(&bytes[4..]), be32(&bytes[8..]), bytes[12], bytes[13]);
    if w == 0 || h == 0 || !(3..=4).contains(&channels) || colorspace > 1 || magic != u32::from_be_bytes(*b"qoif") || h >= PIXELS_MAX / w {
        return None;
    }
    let c = channels as usize;
    let mut pixels = crate::room::filled(w as usize * h as usize * c).ok()?;
    go_on(bytes, &mut State::new(), c, &mut pixels);
    Some((w, h, channels, pixels))
}

/// How far a file is decoded: what the next pixel goes by.
#[derive(Clone)]
pub(crate) struct State {
    index: [[u8; 4]; 64],
    px: [u8; 4],
    run: u32,
    /// The place in the file.
    pub at: usize,
}

impl State {
    pub fn new() -> State {
        State { index: [[0; 4]; 64], px: [0, 0, 0, 255], run: 0, at: 14 }
    }
}

/// The next pixels of the file, `c` samples each, as many as `out` holds: the
/// last one again and again where the data runs out. (`bytes` holds a header
/// and closing bytes at least.)
pub(crate) fn go_on(bytes: &[u8], state: &mut State, c: usize, out: &mut [u8]) {
    let State { mut index, mut px, mut run, at: mut p } = *state;
    let chunks_len = bytes.len() - PADDING.len();
    for to in out.chunks_exact_mut(c) {
        if run > 0 {
            run -= 1;
        } else if p < chunks_len {
            let b1 = bytes[p];
            p += 1;
            if b1 == 0xfe {
                px[..3].copy_from_slice(&bytes[p..p + 3]);
                p += 3;
            } else if b1 == 0xff {
                px.copy_from_slice(&bytes[p..p + 4]);
                p += 4;
            } else {
                match b1 & 0xc0 {
                    0x00 => px = index[b1 as usize],
                    0x40 => {
                        px[0] = px[0].wrapping_add(((b1 >> 4) & 3).wrapping_sub(2));
                        px[1] = px[1].wrapping_add(((b1 >> 2) & 3).wrapping_sub(2));
                        px[2] = px[2].wrapping_add((b1 & 3).wrapping_sub(2));
                    }
                    0x80 => {
                        let b2 = bytes[p];
                        p += 1;
                        let vg = (b1 & 0x3f) as i32 - 32;
                        px[0] = (px[0] as i32 + vg - 8 + ((b2 >> 4) & 0x0f) as i32) as u8;
                        px[1] = (px[1] as i32 + vg) as u8;
                        px[2] = (px[2] as i32 + vg - 8 + (b2 & 0x0f) as i32) as u8;
                    }
                    _ => run = (b1 & 0x3f) as u32,
                }
            }
            let hash = (px[0] as usize * 3 + px[1] as usize * 5 + px[2] as usize * 7 + px[3] as usize * 11) & 63;
            index[hash] = px;
        }
        to.copy_from_slice(&px[..c]);
    }
    *state = State { index, px, run, at: p };
}

/// Width, height and channels of a file that is to be read a few rows at a time,
/// which may be bigger than `decode` takes.
pub(crate) fn size(data: &[u8]) -> Option<(usize, usize, usize)> {
    let (w, h, channels) = head(data).ok()?;
    (data.len() >= 14 + PADDING.len() && data[13] <= 1).then_some((w as usize, h as usize, channels as usize))
}

/// Whether the file has its closing bytes.
pub(crate) fn ends(data: &[u8]) -> bool {
    data[data.len().saturating_sub(4096)..].windows(PADDING.len()).any(|win| win == PADDING)
}

/// `_read_codec("qoi")`.
pub fn read(data: &[u8], budget: Budget) -> Read {
    let (w, h, channels) = head(data)?;
    // (the room check of `_codec_header`)
    check_room(w as usize, h as usize, channels as usize, budget, "QOI")?;
    let Some((w, h, channels, pixels)) = decode(data) else {
        return Err(said("qoi_decode returned NULL"));
    };
    Ok(Decoded {
        width: w as usize,
        height: h as usize,
        channels: channels as usize,
        samples: Samples::U8(pixels),
        warning: if ends(data) { None } else { Some(INCOMPLETE.to_string()) },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tiny_file() {
        // 2 x 1 RGB: QOI_OP_RGB (10, 20, 30), then QOI_OP_RUN of 1.
        let mut f = b"qoif\0\0\0\x02\0\0\0\x01\x03\0".to_vec();
        f.extend([0xfe, 10, 20, 30, 0xc0]);
        f.extend(PADDING);
        let (w, h, c, px) = decode(&f).unwrap();
        assert_eq!((w, h, c, px), (2, 1, 3, vec![10, 20, 30, 10, 20, 30]));
        let mut bad = f.clone();
        bad[13] = 2; // colorspace
        assert!(decode(&bad).is_none());
    }
}
