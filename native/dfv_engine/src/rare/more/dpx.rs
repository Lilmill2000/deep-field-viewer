//! DPX, the film scans of SMPTE 268M: one picture of grey, RGB or RGB with its
//! opacity, of 8, 10, 12 or 16 bits, either byte order, the three ways to lay 10
//! and 12 bits in words, and all eight ways it may lie. What a scanner counted
//! in densities ("printing density", "logarithmic") is shown as Kodak's Cineon
//! rule has it, which is how compositing programs show it: 95 is black, 685
//! white, 0.002 of a density each at a film's gamma of 0.6, and that light
//! through sRGB's curve. Anything else is shown by its numbers.

use std::sync::{Mutex, PoisonError};

use super::super::legacy::rows::{at_a_time, room};
use super::super::tone::srgb_curve;
use super::super::{zeroed, Array, Got, Read, Values};
use crate::budget::Budget;
use crate::rich::read::places;
use crate::sink::upright_size;
use crate::small::{said, Refused};
use crate::work::{spread, workers_for_in, COPY_BYTES};

const NAME: &str = "DPX";

pub fn is(head: &[u8]) -> bool {
    head.starts_with(b"SDPX") || head.starts_with(b"XPDS")
}

/// How the samples lie in the file.
#[derive(Clone, Copy, PartialEq)]
enum Lay {
    Bytes,
    /// 16 bits each, moved so far to the right.
    Wide(u32),
    /// Three of 10 bits in a word of 32, with so many empty bits below; grey
    /// begins at the lowest.
    Three(u32, bool),
    /// One behind the other in words of 32 bits, from the lowest on.
    Dense,
}

pub fn read(data: &[u8], budget: Budget) -> Read {
    let big = data.starts_with(b"S");
    if data.len() < 852 {
        return Err(said("its head is cut short"));
    }
    let word = |at: usize| number(&data[at..at + 4], big) as usize;
    let half = |at: usize| number(&data[at..at + 2], big) as usize;
    let (turn, w, h) = (half(768), word(772), word(776));
    let (what, transfer, depth, packing, coded) = (data[800], data[801], data[803], half(804), half(806));
    let (at, after) = (if word(808) == u32::MAX as usize || word(808) == 0 { word(4) } else { word(808) }, word(812));
    let after = if after == u32::MAX as usize { 0 } else { after };
    let channels = match what {
        6 => 1,
        50 => 3,
        51 | 52 => 4,
        _ => return Err(said(format!("samples of the kind {what}, which aren't read: grey and RGB are"))),
    };
    let lay = match (depth, packing) {
        (8, _) => Lay::Bytes,
        (16, _) => Lay::Wide(0),
        (10, 1) => Lay::Three(2, channels == 1),
        (10, 2) => Lay::Three(0, channels == 1),
        (12, 1) => Lay::Wide(4),
        (12, 2) => Lay::Wide(0),
        (10 | 12, 0) => Lay::Dense,
        _ => return Err(said(format!("{depth} bits a sample, laid out in the way {packing}"))),
    };
    if coded == 1 {
        return Err(said("its rows are packed, which isn't read"));
    }
    // (As EXIF counts the ways a picture lies. It is turned into a buffer of its own.)
    let turn = *[1, 2, 4, 3, 5, 6, 8, 7].get(turn).unwrap_or(&1);
    if w == 0 || h == 0 {
        return Err(said("the picture has no pixels"));
    }
    let depth = depth as usize;
    let across = w * channels;
    let line = match lay {
        Lay::Three(..) => across.div_ceil(3) * 4,
        Lay::Dense => (across * depth).div_ceil(32) * 4,
        Lay::Wide(_) => across * 2,
        Lay::Bytes => across,
    };
    // Rows begin at whole words, but some programs never fill them up.
    let have = data.len().saturating_sub(at.max(852));
    let filled = line.next_multiple_of(4) + after;
    let step = if filled as u128 * h as u128 <= have as u128 + (filled - line) as u128 { filled } else { line };
    let bytes = if depth == 8 { channels } else { channels * 2 };
    room(w, h, bytes << (turn > 1) as usize, budget, NAME, have, step as u128 * h as u128 - (step - line) as u128)?;

    let from = |y: usize| &data[at + y * step..][..line];
    let shape = (w, h, channels, turn);
    let values = if lay == Lay::Bytes {
        Values::U8(rows(shape, budget, &|y, out: &mut [u8]| {
            out.copy_from_slice(from(y));
            if what == 52 {
                out.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.reverse());
            }
        })?)
    } else {
        // (Its opacity is a plain number all the same.)
        let light = matches!(transfer, 1 | 3).then(|| from_densities(depth)).transpose()?;
        let whole = (1u32 << depth) - 1;
        Values::U16(rows(shape, budget, &|y, out: &mut [u16]| {
            samples(from(y), lay, depth, big, out);
            if what == 52 {
                out.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.reverse());
            }
            if let Some(light) = &light {
                for p in out.chunks_exact_mut(channels) {
                    let (ink, opacity) = p.split_at_mut(channels.min(3));
                    ink.iter_mut().for_each(|v| *v = light[*v as usize]);
                    opacity.iter_mut().for_each(|v| *v = (*v as u32 * 65535 / whole) as u16);
                }
            }
        })?)
    };
    let (width, height) = upright_size(turn, w as u32, h as u32);
    let mut got = Got::new(Array { width: width as usize, height: height as usize, channels, values });
    got.bits = Some(depth as u8);
    got.tone.depth = (depth > 8 && !matches!(transfer, 1 | 3)).then_some(depth as u32);
    got.tone.rounded = matches!(transfer, 1 | 3);
    Ok(got)
}

fn number(b: &[u8], big: bool) -> u32 {
    let one = |v: u32, b: &u8| v << 8 | *b as u32;
    if big { b.iter().fold(0, one) } else { b.iter().rev().fold(0, one) }
}

/// The samples of a row, as numbers of `depth` bits.
fn samples(from: &[u8], lay: Lay, depth: usize, big: bool, out: &mut [u16]) {
    let words = from.as_chunks::<4>().0.iter().map(|b| if big { u32::from_be_bytes(*b) } else { u32::from_le_bytes(*b) });
    match lay {
        Lay::Bytes => {}
        Lay::Wide(shift) => {
            let most = ((1u32 << depth) - 1) as u16;
            for (v, b) in out.iter_mut().zip(from.as_chunks::<2>().0) {
                *v = (if big { u16::from_be_bytes(*b) } else { u16::from_le_bytes(*b) } >> shift).min(most);
            }
        }
        Lay::Three(empty, lowest_first) => {
            let places = if lowest_first { [0, 10, 20] } else { [20, 10, 0] };
            for (some, word) in out.chunks_mut(3).zip(words) {
                some.iter_mut().zip(places).for_each(|(v, at)| *v = (word >> empty >> at & 0x3FF) as u16);
            }
        }
        Lay::Dense => {
            let (mut held, mut bits, mut words) = (0u64, 0, words);
            for v in out {
                if bits < depth {
                    held |= (words.next().unwrap_or(0) as u64) << bits;
                    bits += 32;
                }
                *v = (held & ((1 << depth) - 1)) as u16;
                (held, bits) = (held >> depth, bits - depth);
            }
        }
    }
}

/// What a number of `depth` bits that stands for a density of film is on the
/// screen, in 16 bits.
fn from_densities(depth: usize) -> Result<Vec<u16>, crate::error::Error> {
    let light = |v: f64| 10f64.powf((v - 685.0) * 0.002 / 0.6);
    let black = light(95.0);
    let steps = 1usize << depth;
    let shown = |v: usize| srgb_curve(((light(v as f64 * 1023.0 / (steps - 1) as f64) - black) / (1.0 - black)).clamp(0.0, 1.0));
    crate::room::collected(steps, (0..steps).map(|v| (shown(v) * 65535.0 + 0.5) as u16))
}

/// The rows that `row` makes of a picture of so many pixels, rows and samples a
/// pixel, stored turned as EXIF counts it; upright.
fn rows<T: Copy + Default + Send>(
    (w, h, channels, turn): (usize, usize, usize, u8),
    budget: Budget,
    row: &(dyn Fn(usize, &mut [T]) + Sync),
) -> Result<Vec<T>, Refused> {
    let line = w * channels;
    let mut px = zeroed::<T>(line * h)?;
    let some = at_a_time(line);
    let workers = workers_for_in(px.len(), COPY_BYTES, budget.workers);
    let parts: Vec<_> = px.chunks_mut(some * line).map(Mutex::new).collect();
    spread(parts.len(), workers, |i| {
        let mut part = parts[i].lock().unwrap_or_else(PoisonError::into_inner);
        part.chunks_exact_mut(line).enumerate().for_each(|(y, out)| row(i * some + y, out));
    });
    drop(parts);
    if turn == 1 {
        return Ok(px);
    }
    let (first, across, down) = places(turn, w as u32, h as u32);
    let mut out = zeroed::<T>(px.len())?;
    for (y, row) in px.chunks_exact(line).enumerate() {
        for (x, from) in row.chunks_exact(channels).enumerate() {
            let to = (first as isize + x as isize * across + y as isize * down) as usize * channels;
            out[to..to + channels].copy_from_slice(from);
        }
    }
    Ok(out)
}
