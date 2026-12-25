//! ICNS, the icons of macOS: after Pillow's `IcnsImagePlugin`, the largest
//! picture of a file: a PNG or a JPEG 2000 (from 128 pixels on, today), packed
//! colours with their opacities apart, or all four packed together ("ARGB", the
//! small ones that macOS 11 writes, which Pillow doesn't know). Where Pillow
//! prefers one of 48 pixels to one of 32 that a fine screen shows in 64, the one
//! with more pixels is taken here (GATE1 1.4 item 47). The oldest icons, of 1, 4
//! and 8 bits a pixel, aren't read.

use std::path::Path;

use super::super::icon::{check_side, png_frame};
use super::super::{check_room, jp2, Array, Got, Read, Values};
use super::rows::{be32, from_planes, Page};
use crate::budget::{png_size_impossible_head, Budget};
use crate::error::Error;
use crate::messages;
use crate::png::{chunks_before_idat, libpng_icc};
use crate::room;
use crate::small::{said, Refused};

pub const READY: bool = true;
const NAME: &str = "ICNS";

/// The pictures an icon may have, the largest first: name and side in pixels,
/// and where the opacities are, if its colours are packed without them.
const PICTURES: [(&[u8; 4], usize, Option<&[u8; 4]>); 21] = [
    (b"ic10", 1024, None), (b"ic09", 512, None), (b"ic14", 512, None), (b"ic08", 256, None), (b"ic13", 256, None),
    (b"ic07", 128, None), (b"it32", 128, Some(b"t8mk")), (b"icp6", 64, None), (b"ic12", 64, None),
    (b"SB24", 48, None), (b"ih32", 48, Some(b"h8mk")), (b"icsB", 36, None), (b"icp5", 32, None), (b"ic05", 32, None),
    (b"ic11", 32, None), (b"il32", 32, Some(b"l8mk")), (b"sb24", 24, None), (b"icsb", 18, None),
    (b"icp4", 16, None), (b"ic04", 16, None), (b"is32", 16, Some(b"s8mk")),
];

pub fn read(_file: &Path, data: &[u8], budget: Budget) -> Read {
    // Its parts: a name, the length with these 8 bytes, and what is in it. Kept are
    // the pictures and their opacities, the last of each name: a file may have
    // millions of others.
    let (mut found, mut at) = ([(None, None); PICTURES.len()], 8);
    while let (Some(name), Some(len)) = (data.get(at..at + 4), be32(data, at + 4)) {
        if len < 8 {
            break;
        }
        let part = &data[at + 8..data.len().min(at + len)];
        for ((picture, _, mask), (blob, alphas)) in PICTURES.iter().zip(&mut found) {
            if name == *picture {
                *blob = Some(part);
            } else if mask.is_some_and(|mask| name == mask) {
                *alphas = Some(part);
            }
        }
        at += len;
    }
    let mut why = None;
    for ((_, side, mask), (blob, alphas)) in PICTURES.into_iter().zip(found) {
        let Some(blob) = blob else { continue };
        let got = match mask {
            Some(_) => packed(blob, side, alphas, budget),
            None if blob.starts_with(b"ARGB") => argb(&blob[4..], side, budget),
            None => from_file(blob, budget),
        };
        match got {
            // (The next one, when this one is damaged; with a word, if it is smaller.)
            Err(Refused::Said(words)) => why = why.or(Some((side, words))),
            Ok(mut got) if why.as_ref().is_some_and(|w| w.0 > side) => {
                got.warning = Some(messages::DAMAGED_PART.to_string());
                return Ok(got);
            }
            got => return got,
        }
    }
    Err(said(why.map_or("it has no picture in full colour".into(), |w| w.1)))
}

/// A PNG or a JPEG 2000.
fn from_file(blob: &[u8], budget: Budget) -> Read {
    let impossible = || Refused::Error(Error::damaged(messages::DAMAGED_PART));
    if !blob.starts_with(b"\x89PNG\r\n\x1a\n") {
        if [&b"\xff\x4f\xff\x51"[..], b"\0\0\0\x0cjP  ", b"\r\n\x87\n"].iter().any(|m| blob.starts_with(m)) {
            return jp2::whole(blob, budget, &|w, h| check_side(w as u64, h as u64, NAME));
        }
        return Err(said("a picture of an unknown kind"));
    }
    if png_size_impossible_head(blob, blob.len() as u64).is_some() {
        return Err(impossible());
    }
    let side = |at: usize| be32(blob, at).unwrap_or(0);
    check_side(side(16) as u64, side(20) as u64, NAME)?;
    check_room(side(16), side(20), 3, budget, NAME)?;
    let (width, height, rgb, grey) = png_frame(blob)?;
    let mut got = Got::new(Array { width, height, channels: 3, values: Values::U8(rgb) });
    got.icc = if grey { None } else { libpng_icc(blob, &chunks_before_idat(blob).iccp, true) };
    Ok(got)
}

/// Red, green and blue, each packed (or pixel by pixel as they are, by the length).
fn packed(blob: &[u8], side: usize, alphas: Option<&[u8]>, budget: Budget) -> Read {
    let count = side * side;
    // (Those of 128 pixels have four zeros first.)
    let blob = if side == 128 { blob.strip_prefix(&[0; 4]).unwrap_or(blob) } else { blob };
    let planes = if blob.len() == count * 3 {
        (0..3).flat_map(|c| blob.iter().skip(c).step_by(3)).copied().collect()
    } else {
        unpack(blob, count * 3)?
    };
    let alphas = alphas.filter(|a| a.len() >= count);
    page(&[&planes[..count], &planes[count..count * 2], &planes[count * 2..], alphas.unwrap_or(&[])][..3 + alphas.is_some() as usize], side, budget)
}

/// The opacities first, then the colours, all packed.
fn argb(blob: &[u8], side: usize, budget: Budget) -> Read {
    let count = side * side;
    let all = unpack(blob, count * 4)?;
    page(&[&all[count..count * 2], &all[count * 2..count * 3], &all[count * 3..], &all[..count]], side, budget)
}

fn page(planes: &[&[u8]], side: usize, budget: Budget) -> Read {
    Page::new(side, side, 3, budget, NAME, 0, 0)?.rows(budget, &|y, out| {
        let rows: Vec<&[u8]> = planes.iter().map(|p| &p[y * side..(y + 1) * side]).collect();
        from_planes(&rows, out)
    })
}

/// `n` numbers: below 80 so many and one more as they are, from 80 on the next
/// one 3 to 130 times.
fn unpack(mut from: &[u8], n: usize) -> Result<Vec<u8>, Refused> {
    let mut out = Vec::new();
    room::more(&mut out, n + 130)?;
    while out.len() < n {
        from = match *from {
            [count, value, ref after @ ..] if count >= 0x80 => {
                out.extend(std::iter::repeat_n(value, count as usize - 125));
                after
            }
            [count, ref after @ ..] if count < 0x80 && after.len() > count as usize => {
                let (run, after) = after.split_at(count as usize + 1);
                out.extend(run);
                after
            }
            _ => return Err(said("its packed colours end too soon")),
        };
    }
    out.truncate(n);
    Ok(out)
}
