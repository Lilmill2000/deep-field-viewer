//! The kinds whose rows have no place of their own in the file (`super`): those
//! packed run by run (TGA, PCX, BMP, Radiance HDR), and QOI, where each pixel
//! goes by those before it.

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use super::cut::{bmp_head, packed, take, Reader, Size};
use super::{damaged, going_on, left_out, lock, said, show, At, Found, Rows, Source};
use crate::error::Error;
use crate::mapped::Mapped;
use crate::messages::INCOMPLETE;
use crate::rare::{pcx, rgbe, zeroed, Array, Got, Values};
use crate::small::{bmp, qoi, tga};
use crate::store::Order;

// -- TGA -----------------------------------------------------------------------

struct Tga {
    data: Arc<Mapped>,
    info: tga::Info,
    /// Whether the last channel is clear everywhere, once that has been looked at.
    clear: Mutex<Option<bool>>,
}

pub(super) fn tga(from: &Source) -> Option<Found> {
    tga::size_check(&from.data).ok()?;
    let info = tga::info(&from.data).ok()?;
    let (width, height, bytes) = (info.width, info.height, info.pixel_size + info.samples + 1);
    from.wants(width, height).then_some(())?;
    if info.rle {
        from.holds(width, height, 128)?;
    }
    let order = match (info.rle, info.topdown) {
        (false, _) => Order::Any,
        (_, true) => Order::Down,
        _ => Order::Up,
    };
    let (start, grey, alpha) = (At::Byte(info.pixel_offset, 0, 0), info.samples <= 2, info.samples % 2 == 0 && info.alpha_bits > 0);
    let rows = Tga { data: from.data.clone(), info, clear: Mutex::new(None) };
    rows.some(&mut start.copied().ok()?, 0, 1)?;
    Some(Found { grey, alpha, more: left_out(alpha, 8), ..Found::new((width, height), order, start, bytes, Box::new(rows), "TGA via imagecodecs") })
}

impl Tga {
    /// Go over `n` pixels of a packed file. `at`: the place, what is left of the
    /// packet it lies in, and whether that is a run (whose pixel is there).
    fn over(&self, at: &mut At, mut n: usize) -> Option<()> {
        let At::Byte(at, left, run) = at else { return None };
        while n > 0 {
            if *left == 0 {
                let head = *self.data.get(*at)? as usize;
                (*at, *left, *run) = (*at + 1, (head & 0x7F) + 1, head >> 7);
            }
            let k = n.min(*left);
            (n, *left) = (n - k, *left - k);
            if *run == 0 {
                *at += k * self.info.pixel_size;
            } else if *left == 0 {
                *at += self.info.pixel_size;
            }
        }
        (*at <= self.data.len()).then_some(())
    }

    /// The samples of `n` rows from row `f` of the file on, the upper row first.
    fn some(&self, at: &mut At, f: usize, n: usize) -> Option<Vec<u8>> {
        let (data, info) = (&*self.data, &self.info);
        let size = info.pixel_size;
        let mut file = data[..info.pixel_offset].to_vec();
        if info.rle {
            let &mut At::Byte(mut from, left, run) = at else { return None };
            self.over(at, n * info.width)?;
            let &mut At::Byte(to, more, into) = at else { return None };
            if left > 0 {
                let k = left.min(n * info.width);
                file.push((run << 7 | (k - 1)) as u8);
                let bytes = if run == 1 { size } else { k * size };
                take(data, from, bytes, &mut file)?;
                from += bytes;
            }
            let to = if more > 0 && into == 1 { to + size } else { to };
            if from < to && left < n * info.width {
                take(data, from, to - from, &mut file)?;
            }
        } else {
            let row = info.width * size;
            take(data, info.pixel_offset + f * row, n * row, &mut file)?;
        }
        let mut info = info.clone();
        info.height = n;
        tga::decode(&file, &info).ok()
    }

    /// Whether what may be transparency is none, as it is clear everywhere.
    fn no_alpha(&self, cancel: &AtomicI32) -> Result<bool, Error> {
        let (w, h, c) = (self.info.width, self.info.height, self.info.samples);
        if c % 2 == 1 || self.info.alpha_bits == 0 {
            return Ok(true);
        }
        let mut clear = lock(&self.clear);
        if let Some(clear) = *clear {
            return Ok(clear);
        }
        let mut at = At::Byte(self.info.pixel_offset, 0, 0);
        let n = ((1 << 20) / w).max(1);
        for f in (0..h).step_by(n) {
            going_on(cancel)?;
            let some = self.some(&mut at, f, n.min(h - f)).ok_or_else(damaged)?;
            if some.iter().skip(c - 1).step_by(c).any(|&a| a != 0) {
                *clear = Some(false);
                return Ok(false);
            }
        }
        *clear = Some(true);
        Ok(true)
    }
}

impl Rows for Tga {
    fn rows(&self, at: &mut At, y0: usize, y1: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
        let (w, c, n) = (self.info.width, self.info.samples, y1 - y0);
        let opaque = self.no_alpha(cancel)?;
        let mut some = self.some(at, if self.info.topdown { y0 } else { self.info.height - y1 }, n).ok_or_else(damaged)?;
        if opaque && c % 2 == 0 {
            some.iter_mut().skip(c - 1).step_by(c).for_each(|a| *a = 255);
        }
        show(&Got::new(Array { width: w, height: n, channels: c, values: Values::U8(some) }), 0, w, out)
    }

    fn pass(&self, at: &mut At, rows: usize, _cancel: &AtomicI32) -> Result<(), Error> {
        self.over(at, rows * self.info.width).ok_or_else(damaged)
    }
}

// -- PCX -----------------------------------------------------------------------

/// PCX: each row begins on a byte of its own (a run ends with its row).
pub(super) fn pcx(from: &Source) -> Option<Found> {
    let pcx::Lies { width, height, line, as_said } = pcx::lies(&from.data)?;
    from.wants(width, height).then_some(())?;
    from.holds(width, height, (63 * width).div_ceil(line))?;
    let cut = Arc::new(AtomicBool::new(false));
    let (ended, data, again) = (cut.clone(), from.data.clone(), from.data.clone());
    // Where `rows` rows more begin, and whether they are all there.
    let over = move |at: usize, rows: usize| {
        let mut at = at;
        for _ in 0..rows {
            let mut x = 0;
            while x < line {
                let Some(&b) = again.get(at) else { return (again.len(), false) };
                (x, at) = if b >= 0xC0 { (x + (b & 0x3F) as usize, at + 2) } else { (x + 1, at + 1) };
            }
        }
        (at.min(again.len()), at <= again.len())
    };
    let pass = {
        let over = over.clone();
        move |at: &mut At, rows| {
            let At::Byte(at, ..) = at else { return None };
            *at = over(*at, rows).0;
            Some(())
        }
    };
    // The palette of 256 colours is the file's last.
    let tail = if data[3] == 8 && data[65] == 1 && data.len() >= 128 + 769 { data.len() - 769 } else { data.len() };
    let make = move |at: &mut At, y0: usize, y1: usize| {
        let At::Byte(at, ..) = at else { return None };
        let (to, whole) = over(*at, y1 - y0);
        let mut file = data[..128].to_vec();
        let last = u16::from_le_bytes([data[6], data[7]]) as usize + (y1 - y0) - 1;
        file[10..12].copy_from_slice(&(last as u16).to_le_bytes());
        take(&data, *at, to - *at, &mut file)?;
        if !whole {
            // (What isn't there is black.)
            cut.store(true, Relaxed);
            crate::room::more(&mut file, (y1 - y0) * line).ok()?;
            file.resize(file.len() + (y1 - y0) * line, 0);
        }
        crate::room::more(&mut file, data.len() - tail).ok()?;
        file.extend_from_slice(&data[tail..]);
        *at = to;
        Some((file, 0))
    };
    let size = Size { width, height, unit: 1, bytes: 12 };
    let readers: &[Reader] = if as_said { &[("imagecodecs", "PCX", |_, d, b| pcx::read_as_said(d, b))] } else { &[("Pillow", "PCX", pcx::read)] };
    let found = packed(from, size, Order::Down, At::Byte(128, 0, 0), readers, Box::new(make), Some(Box::new(pass)))?;
    Some(Found { rows: Box::new(Short { rows: found.rows, cut: ended }), ..found })
}

/// Rows that are shown with a warning once some were missing.
struct Short {
    rows: Box<dyn Rows>,
    cut: Arc<AtomicBool>,
}

impl Rows for Short {
    fn rows(&self, at: &mut At, y0: usize, y1: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
        self.rows.rows(at, y0, y1, out, cancel)
    }

    fn pass(&self, at: &mut At, rows: usize, cancel: &AtomicI32) -> Result<(), Error> {
        self.rows.pass(at, rows, cancel)
    }

    fn warning(&self) -> Option<String> {
        self.cut.load(Relaxed).then(|| INCOMPLETE.to_string())
    }
}

// -- BMP -----------------------------------------------------------------------

/// A BMP packed run by run. `At`: the place, the column there, and how many rows
/// further down it is than the row that is to be read.
pub(super) fn bmp(from: &Source, info: bmp::Info, readers: &'static [Reader]) -> Option<Found> {
    let data = from.data.clone();
    let (width, height) = (info.width, info.height);
    // (Rows without a colour take one code each.)
    if (data.len() - info.offbits as usize) / 2 < height {
        from.holds(width, height, 255)?;
    }
    let end = data.len().min(info.offbits as usize + info.size_image as usize);
    let (start, order) = (At::Byte(info.offbits as usize, 0, 0), if info.topdown { Order::Down } else { Order::Up });
    let (again, half) = (data.clone(), info.compression == bmp::RLE4);
    let over = move |at: &mut At, rows: usize| {
        let At::Byte(s, x, y) = at else { return None };
        while *y < rows {
            if *s + 1 >= end {
                (*s, *y) = (end, rows);
                break;
            }
            let (count, code) = (again[*s] as usize, again[*s + 1] as usize);
            *s += 2;
            let n = match (count, code) {
                (0, 0) => {
                    (*x, *y) = (0, *y + 1);
                    continue;
                }
                (0, 1) => {
                    *s = end;
                    continue;
                }
                (0, 2) => {
                    if *s + 1 < end {
                        (*x, *y) = (*x + again[*s] as usize, *y + again[*s + 1] as usize);
                    }
                    *s += 2;
                    continue;
                }
                (0, n) => {
                    *s += (if half { n.div_ceil(2) } else { n }).next_multiple_of(2);
                    n
                }
                (n, _) => n,
            };
            // (Of what would go over the row's end nothing is drawn.)
            *x = (*x).max(width.min(*x + n));
        }
        *y -= rows;
        Some(())
    };
    let pass = over.clone();
    let make = move |at: &mut At, y0: usize, y1: usize| {
        let &mut At::Byte(from, mut x, mut y) = at else { return None };
        over(at, y1 - y0)?;
        let &mut At::Byte(to, ..) = at else { return None };
        let mut rows = Vec::new();
        while x > 0 || y > 0 {
            let (right, down) = (x.min(255), y.min(255));
            rows.extend([0, 2, right as u8, down as u8]);
            (x, y) = (x - right, y - down);
        }
        take(&data, from.min(end), to.min(end).saturating_sub(from), &mut rows)?;
        rows.extend([0, 1]);
        let mut file = bmp_head(&data, &info, y1 - y0, rows.len());
        crate::room::more(&mut file, rows.len()).ok()?;
        file.append(&mut rows);
        Some((file, 0))
    };
    packed(from, Size { width, height, unit: 1, bytes: 6 }, order, start, readers, Box::new(make), Some(Box::new(pass)))
}

// -- Radiance HDR ----------------------------------------------------------------

struct Rgbe {
    data: Arc<Mapped>,
    width: usize,
    turn: u8,
}

/// Radiance HDR stored row by row. `At`: the place, and 1 once the rows aren't packed.
pub(super) fn rgbe(from: &Source) -> Option<Found> {
    let (height, width, turn, start) = rgbe::header(&from.data).ok()?;
    if turn & 4 != 0 || !from.wants(width, height) {
        return None;
    }
    from.holds(width, height, 32)?;
    let start = At::Byte(start, !rgbe::packs(width) as usize, 0);
    let rows = Rgbe { data: from.data.clone(), width, turn };
    rows.pass(&mut start.copied().ok()?, 1, &AtomicI32::new(0)).ok()?;
    let order = if turn & 2 != 0 { Order::Up } else { Order::Down };
    Some(Found { bits: 32, more: left_out(false, 32), ..Found::new((width, height), order, start, 12, Box::new(rows), "Radiance HDR via imagecodecs") })
}

impl Rows for Rgbe {
    fn rows(&self, at: &mut At, y0: usize, y1: usize, out: &mut [u8], _cancel: &AtomicI32) -> Result<(), Error> {
        let (w, h) = (self.width, y1 - y0);
        let At::Byte(at, flat, _) = at else { return Err(damaged()) };
        let mut light = zeroed::<f32>(w * h * 3).map_err(said)?;
        let (from, mut is_flat) = (*at, *flat == 1);
        *at = rgbe::pixels(&self.data, from, &mut is_flat, w, h, &mut light).map_err(|_| damaged())?;
        *flat = is_flat as usize;
        self.data.release(from, *at - from);
        if self.turn & 2 != 0 {
            for y in 0..h / 2 {
                let (top, foot) = light.split_at_mut((h - 1 - y) * w * 3);
                top[y * w * 3..(y + 1) * w * 3].swap_with_slice(&mut foot[..w * 3]);
            }
        }
        if self.turn & 1 != 0 {
            light.chunks_exact_mut(w * 3).for_each(|row| {
                row.reverse();
                row.chunks_exact_mut(3).for_each(|px| px.reverse());
            });
        }
        show(&Got::new(Array { width: w, height: h, channels: 3, values: Values::F32(light) }), 0, w, out)
    }

    fn pass(&self, at: &mut At, rows: usize, _cancel: &AtomicI32) -> Result<(), Error> {
        let At::Byte(at, flat, _) = at else { return Err(damaged()) };
        for _ in 0..rows {
            if *flat == 0 {
                match rgbe::row_end(&self.data, *at, self.width).ok_or_else(damaged)? {
                    Some(end) => *at = end,
                    None => *flat = 1,
                }
            }
            if *flat == 1 {
                *at += self.width * 4;
            }
        }
        if *at <= self.data.len() { Ok(()) } else { Err(damaged()) }
    }
}

// -- QOI -----------------------------------------------------------------------

struct Qoi {
    data: Arc<Mapped>,
    width: usize,
    channels: usize,
    cut: bool,
}

pub(super) fn qoi(from: &Source) -> Option<Found> {
    let (width, height, channels) = qoi::size(&from.data)?;
    from.wants(width, height).then_some(())?;
    from.holds(width, height, 124)?;
    let start = At::Qoi(Box::new(qoi::State::new()));
    let rows = Qoi { data: from.data.clone(), width, channels, cut: !qoi::ends(&from.data) };
    Some(Found { alpha: channels == 4, more: left_out(channels == 4, 8), ..Found::new((width, height), Order::Down, start, 4, Box::new(rows), "QOI via imagecodecs") })
}

impl Rows for Qoi {
    fn rows(&self, at: &mut At, y0: usize, y1: usize, out: &mut [u8], _cancel: &AtomicI32) -> Result<(), Error> {
        let At::Qoi(state) = at else { return Err(damaged()) };
        let from = state.at;
        if self.channels == 3 {
            qoi::go_on(&self.data, state, 3, out);
        } else {
            let mut px = zeroed::<u8>(self.width * (y1 - y0) * 4).map_err(said)?;
            qoi::go_on(&self.data, state, 4, &mut px);
            show(&Got::new(Array { width: self.width, height: y1 - y0, channels: 4, values: Values::U8(px) }), 0, self.width, out)?;
        }
        self.data.release(from, state.at - from);
        Ok(())
    }

    fn pass(&self, at: &mut At, rows: usize, _cancel: &AtomicI32) -> Result<(), Error> {
        let mut px = zeroed::<u8>(self.width * rows * 3).map_err(said)?;
        let At::Qoi(state) = at else { return Err(damaged()) };
        qoi::go_on(&self.data, state, 3, &mut px);
        Ok(())
    }

    fn slow(&self) -> bool {
        true
    }

    fn warning(&self) -> Option<String> {
        self.cut.then(|| INCOMPLETE.to_string())
    }
}
