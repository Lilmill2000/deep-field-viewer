//! Rows cut out of a picture file (`super`): the file it would be if it held no
//! others, for the kind's own reader. Here the kinds whose rows have their place
//! in the file; those in `packed` are cut in the same way.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;

use super::{damaged, said, show, At, Found, Rows, Source};
use crate::budget::Budget;
use crate::error::Error;
use crate::mapped::Mapped;
use crate::room;
use crate::rare::{dds, pam, pfm, psd, tone_of_pnm, Got, Read};
use crate::small::{bmp, pil, pnm, Refused};
use crate::store::Order;

/// The file of rows `y0..y1`, and how many others it holds above them; None:
/// they aren't all there. (`at`: as for `Rows::rows`.)
type Make = dyn Fn(&mut At, usize, usize) -> Option<(Vec<u8>, usize)> + Send + Sync;
type Pass = dyn Fn(&mut At, usize) -> Option<()> + Send + Sync;

/// A reader of the kind, and what it and the kind are called (`Header::how`).
pub(super) type Reader = (&'static str, &'static str, fn(&Path, &[u8], Budget) -> Read);

pub(super) struct Cut {
    file: PathBuf,
    width: usize,
    make: Box<Make>,
    pass: Option<Box<Pass>>,
    /// The kind's readers: the next has a go when one can't read it.
    readers: &'static [Reader],
    budget: Budget,
}

impl Cut {
    fn read(&self, at: &mut At, y0: usize, y1: usize) -> Result<(Got, usize, &'static str), Error> {
        let (file, skip) = (self.make)(at, y0, y1).ok_or_else(damaged)?;
        let mut why = Refused::Unidentified;
        for &(name, kind, read) in self.readers {
            match read(&self.file, &file, self.budget) {
                Ok(mut got) => {
                    got.kind.get_or_insert_with(|| kind.into());
                    return Ok((got, skip, name));
                }
                Err(e @ Refused::Error(_)) => return Err(said(e)),
                Err(e) => why = e,
            }
        }
        Err(said(why))
    }
}

impl Rows for Cut {
    fn rows(&self, at: &mut At, y0: usize, y1: usize, out: &mut [u8], _cancel: &AtomicI32) -> Result<(), Error> {
        let (got, skip, _) = self.read(at, y0, y1)?;
        show(&got, skip, self.width, out)
    }

    fn pass(&self, at: &mut At, rows: usize, _cancel: &AtomicI32) -> Result<(), Error> {
        self.pass.as_ref().map_or(Some(()), |pass| pass(at, rows)).ok_or_else(damaged)
    }
}

/// What is known of a picture before its rows are read.
pub(super) struct Size {
    pub width: usize,
    pub height: usize,
    pub unit: usize,
    pub bytes: usize,
}

/// Rows that lie in the file one after another.
pub(super) fn found(from: &Source, size: Size, order: Order, readers: &'static [Reader], make: Box<Make>) -> Option<Found> {
    packed(from, size, order, At::Byte(0, 0, 0), readers, make, None)
}

/// Rows that the file has to be gone through for, from `start` on.
pub(super) fn packed(from: &Source, size: Size, order: Order, start: At, readers: &'static [Reader], make: Box<Make>, pass: Option<Box<Pass>>) -> Option<Found> {
    let Size { width, height, unit, bytes } = size;
    from.room(width, height, unit, bytes)?;
    let cut = Cut { file: from.file.clone(), width, make, pass, readers, budget: Budget { ram: from.ram, workers: 1 } };
    // (What the reader makes of the first rows of the file goes for all of them.)
    let n = unit.min(height);
    let y = if order == Order::Up { height - n } else { 0 };
    let (got, _, name) = cut.read(&mut start.copied().ok()?, y, y + n).ok()?;
    (got.array.width == width).then_some(())?;
    Some(Found {
        width,
        height,
        order,
        start,
        unit,
        bytes,
        rows: Box::new(cut),
        bits: got.bits.unwrap_or_else(|| crate::rare::tone::bits_of(&got.array, got.tone)),
        grey: got.array.channels <= 2,
        alpha: matches!(got.array.channels, 2 | 4),
        more: crate::rich::rare::more(&got.array),
        icc: got.icc,
        how: format!("{} via {}", got.kind.as_deref().unwrap_or_default(), got.via.unwrap_or(name)),
        turn: 1,
        ppi: None,
        moves: false,
        apart: None,
    })
}

/// `len` bytes of `data` from `at` on, after what is in `out`.
pub(super) fn take(data: &Mapped, at: usize, len: usize, out: &mut Vec<u8>) -> Option<()> {
    let part = data.get(at..at.checked_add(len)?)?;
    room::more(out, len).ok()?;
    out.extend_from_slice(part);
    data.release(at, len);
    Some(())
}

/// Whether `data` holds `rows` of `row` bytes from `start` on.
fn holds(data: &[u8], start: usize, row: usize, rows: usize) -> Option<()> {
    (start as u128 + row as u128 * rows as u128 <= data.len() as u128).then_some(())
}

pub(super) fn pnm(from: &Source) -> Option<Found> {
    const READERS: &[Reader] = &[("Pillow", "PPM", |_, d, b| pnm::read(d, b).map(|d| Got { tone: tone_of_pnm(d.channels), ..Got::from(d) }))];
    let head = pnm::head(&from.data).ok()?;
    from.wants(head.w, head.h).then_some(())?;
    let (data, start) = (from.data.clone(), head.start);
    // (Pillow's numbers of 9 bits and more take 4 bytes each, and so do those of text.)
    let size = Size { width: head.w, height: head.h, unit: 1, bytes: if head.plain { 48 } else { 12 } };
    if head.plain {
        from.holds(head.w, head.h, 2)?;
        let head = std::sync::Arc::new(head);
        let (next, after) = (head.clone(), data.clone());
        let end = move |at: &At, rows: usize| match at {
            At::Byte(at, ..) => next.text_end(&after, *at, rows),
            _ => None,
        };
        let pass = {
            let end = end.clone();
            move |at: &mut At, rows| {
                *at = At::Byte(end(at, rows)?, 0, 0);
                Some(())
            }
        };
        let make = move |at: &mut At, y0: usize, y1: usize| {
            let (At::Byte(from, ..), to) = (&*at, end(at, y1 - y0)?) else { return None };
            let mut file = head.text(y1 - y0).into_bytes();
            take(&data, *from, to - from, &mut file)?;
            file.push(b'\n');
            *at = At::Byte(to, 0, 0);
            Some((file, 0))
        };
        return packed(from, size, Order::Down, At::Byte(start, 0, 0), READERS, Box::new(make), Some(Box::new(pass)));
    }
    let row = head.row();
    holds(&data, start, row, head.h)?;
    let make = move |_: &mut At, y0: usize, y1: usize| {
        let mut file = head.text(y1 - y0).into_bytes();
        take(&data, start + y0 * row, (y1 - y0) * row, &mut file)?;
        Some((file, 0))
    };
    found(from, size, Order::Any, READERS, Box::new(make))
}

pub(super) fn pam(from: &Source) -> Option<Found> {
    let head = pam::head(&from.data).ok()?;
    from.wants(head.width, head.height).then_some(())?;
    let (data, start, pixel) = (from.data.clone(), head.start, head.count * head.size());
    let row = head.width * pixel;
    holds(&data, start, row, head.height)?;
    let size = Size { width: head.width, height: head.height, unit: 1, bytes: 2 * pixel };
    let make = move |_: &mut At, y0: usize, y1: usize| {
        let mut file = head.text(y1 - y0);
        take(&data, start + y0 * row, (y1 - y0) * row, &mut file)?;
        Some((file, 0))
    };
    found(from, size, Order::Any, &[("this viewer's PAM reader", "picture", |_, d, b| pam::read(d, b))], Box::new(make))
}

/// (Not as Pillow reads one, which goes by the brightest of all pixels: it is only
/// asked when the scale is no number.)
pub(super) fn pfm(from: &Source) -> Option<Found> {
    let head = pfm::head(&from.data)?;
    from.wants(head.width, head.height).then_some(())?;
    let (data, start, pixel) = (from.data.clone(), head.start, if head.colour { 12 } else { 4 });
    let (row, height) = (head.width * pixel, head.height);
    holds(&data, start, row, height)?;
    let size = Size { width: head.width, height, unit: 1, bytes: 2 * pixel };
    let make = move |_: &mut At, y0: usize, y1: usize| {
        let mut file = head.text(y1 - y0);
        take(&data, start + (height - y1) * row, (y1 - y0) * row, &mut file)?;
        Some((file, 0))
    };
    found(from, size, Order::Any, &[("this viewer's PFM reader", "picture", |_, d, b| pfm::read(d, b))], Box::new(make))
}

/// The readers of a BMP, and the start of the file of some of its rows, whose
/// `bytes` bytes follow.
pub(super) const BMP: &[Reader] = &[
    ("imagecodecs", "BMP", |_, d, b| bmp::read(d, b).map(Got::from)),
    ("Pillow", "BMP", |f, d, b| pil::read(f, d, b).map(|(d, kind)| Got { kind: Some(kind.into()), ..d.into() })),
];

pub(super) fn bmp_head(data: &[u8], info: &bmp::Info, rows: usize, bytes: usize) -> Vec<u8> {
    let mut head = data[..info.offbits as usize].to_vec();
    let mut put = |at: usize, v: u32| head[at..at + 4].copy_from_slice(&v.to_le_bytes());
    put(2, 0);
    let long = data[14];
    if long == 12 {
        head[20..22].copy_from_slice(&(rows as u16).to_le_bytes());
    } else {
        put(22, if info.topdown { (rows as i32).wrapping_neg() } else { rows as i32 } as u32);
        if long >= 24 {
            put(34, bytes as u32);
        }
    }
    head
}

pub(super) fn bmp(from: &Source) -> Option<Found> {
    let (info, readers) = match bmp::info(&from.data) {
        Ok(info) => (info, BMP),
        // (Pillow reads one packed run by run that doesn't say how long it is.)
        Err(_) => (bmp::info_of(&from.data, true).ok()?, &BMP[1..]),
    };
    // (Its reader reads some by bands already. What lies before the pixels is
    // copied for every cut.)
    if info.embedded.is_some() || bmp::bands_read(&info) || info.offbits > 1 << 16 || !from.wants(info.width, info.height) {
        return None;
    }
    if matches!(info.compression, bmp::RLE8 | bmp::RLE4) {
        return super::packed::bmp(from, info, readers);
    }
    let (data, row, height) = (from.data.clone(), info.rowstride, info.height);
    let size = Size { width: info.width, height, unit: 1, bytes: 8 };
    let make = move |_: &mut At, y0: usize, y1: usize| {
        let bytes = (y1 - y0) * row;
        let mut file = bmp_head(&data, &info, y1 - y0, bytes);
        let first = if info.topdown { y0 } else { height - y1 };
        take(&data, info.offbits as usize + first * row, bytes, &mut file)?;
        Some((file, 0))
    };
    found(from, size, Order::Any, readers, Box::new(make))
}

pub(super) fn dds(from: &Source) -> Option<Found> {
    let data = &from.data;
    (data.len() > 128).then_some(())?;
    let size = crate::rare::le32(data, 16).zip(crate::rare::le32(data, 12))?;
    from.wants(size.0 as usize, size.1 as usize).then_some(())?;
    let lies = dds::lies(data)?;
    let (height, start, unit, bytes) = (lies.height, lies.start, lies.rows, lies.bytes);
    holds(data, start, bytes, height.div_ceil(unit))?;
    let size = Size { width: lies.width, height, unit, bytes: 8 };
    let data = data.clone();
    let make = move |_: &mut At, y0: usize, y1: usize| {
        // One picture of one size, of these rows.
        let mut file = data[..start].to_vec();
        let mut put = |at: usize, v: u32| file[at..at + 4].copy_from_slice(&v.to_le_bytes());
        let was = |at: usize| crate::rare::le32(&data, at).unwrap_or(0);
        put(8, was(8) & !0x82_0000);
        put(12, (y1 - y0) as u32);
        put(28, 0);
        put(112, 0);
        if start == 148 {
            put(136, was(136) & !4);
            put(140, was(140).min(1));
        }
        take(&data, start + y0 / unit * bytes, (y1.div_ceil(unit) - y0 / unit) * bytes, &mut file)?;
        Some((file, 0))
    };
    found(from, size, Order::Any, &[("imagecodecs", "DDS", |_, d, b| dds::read_codec(d, b)), ("Pillow", "picture", dds::read_pillow)], Box::new(make))
}

pub(super) fn psd(from: &Source) -> Option<Found> {
    let data = &from.data;
    let head = psd::head(data).ok()?;
    from.wants(head.width, head.height).then_some(())?;
    let (height, icc) = (head.height, head.icc());
    let (pixel, plane) = (head.keep * head.depth as usize / 8, height);
    let row = head.width * head.depth as usize / 8;
    let size = Size { width: head.width, height, unit: 1, bytes: 3 * pixel };
    // Where each row of each channel begins, or the first one.
    let (keep, item, start) = (head.keep, head.item, head.start);
    let list = start + head.channels * height * item;
    let mut begins = Vec::new();
    if head.compression == 1 {
        let mut at = list;
        room::more(&mut begins, keep * height + 1).ok()?;
        for count in data.get(start..start + keep * height * item)?.chunks_exact(item) {
            begins.push(at);
            at = at.checked_add(count.iter().fold(0, |v, &b| v << 8 | b as usize))?;
        }
        begins.push(at);
        holds(data, at, 0, 0)?;
    } else {
        holds(data, start, row, keep * height)?;
    }
    let data = data.clone();
    let make = move |_: &mut At, y0: usize, y1: usize| {
        let mut file = psd::head(&data).ok()?.text(y1 - y0);
        let of = |c: usize| (c * plane + y0, c * plane + y1);
        if begins.is_empty() {
            for (a, _) in (0..keep).map(of) {
                take(&data, start + a * row, (y1 - y0) * row, &mut file)?;
            }
            return Some((file, 0));
        }
        room::more(&mut file, keep * (y1 - y0) * item).ok()?;
        for (a, b) in (0..keep).map(of) {
            file.extend_from_slice(&data[start + a * item..start + b * item]);
        }
        for (a, b) in (0..keep).map(of) {
            take(&data, begins[a], begins[b] - begins[a], &mut file)?;
        }
        Some((file, 0))
    };
    let readers: &[Reader] = &[("this viewer's Photoshop reader", "Photoshop", |_, d, b| psd::read(d, b)), ("Pillow", "picture", psd::read_pillow)];
    Some(Found { icc, ..found(from, size, Order::Any, readers, Box::new(make))? })
}
