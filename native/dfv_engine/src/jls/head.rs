//! The markers of a JPEG-LS file (ITU-T T.87, annex C): what there is to read,
//! and how.

use super::coding::Coding;
use super::scan::Mixed;
use crate::room;

/// Why there is nothing (more) to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// The file ends too early, or makes no sense.
    Broken(&'static str),
    /// It is sound, but nothing here reads such pictures.
    Unread(&'static str),
    /// There is no memory for its tables.
    NoMemory,
}

fn no_memory<E>(_: E) -> Stop {
    Stop::NoMemory
}

/// The picture, from SOF55 (and LSE type 4, where a side is over 65,535).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    /// Bits of a sample, 2 to 16.
    pub depth: u32,
    /// The components' names, by which a scan calls them.
    pub names: Vec<u8>,
}

/// One scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Said {
    /// Where its data begins.
    pub at: usize,
    /// Its components, by their place in the frame, and the number of the table
    /// each one's values are looked up in (0: none).
    pub parts: Vec<(usize, u8)>,
    pub mixed: Mixed,
    pub coding: Coding,
    /// Coding begins anew every so many rows. 0: it doesn't.
    pub restart: usize,
}

/// Goes through a file's markers, from scan to scan.
#[derive(Debug)]
pub struct Walk {
    at: usize,
    pub frame: Option<Frame>,
    /// MAXVAL, the three steps and RESET, where a file has its own; else 0.
    own: [i32; 5],
    restart: usize,
    /// How the colours were changed before (`undo` in `jls.rs`). 0: not at all.
    pub transform: u8,
    /// The tables for values: number, bytes of an entry, entries.
    pub tables: Vec<(u8, usize, Vec<u8>)>,
    large: Option<(usize, usize)>,
}

/// A number of a few bytes, first byte highest.
fn number(bytes: &[u8]) -> usize {
    bytes.iter().fold(0, |v, &b| v << 8 | b as usize)
}

/// The next marker from `at` on: where the 0xFF is, and the byte behind it.
fn marker(data: &[u8], mut at: usize) -> Option<(usize, u8)> {
    loop {
        // (Many at once: a scan is most of the file.)
        while data.get(at..at + 32).is_some_and(|c| !c.iter().fold(false, |any, &b| any | (b == 0xFF))) {
            at += 32;
        }
        at += data.get(at..)?.iter().position(|&b| b == 0xFF)?;
        match *data.get(at + 1)? {
            code @ 0x80..=0xFE => return Some((at, code)),
            _ => at += 1,
        }
    }
}

/// Where the run of rows begins that comes behind the one at `at`: behind the
/// restart marker. None: the scan ends there.
pub fn next_run(data: &[u8], at: usize) -> Option<usize> {
    marker(data, at).filter(|(_, code)| (0xD0..=0xD7).contains(code)).map(|(next, _)| next + 2)
}

/// Where every `each`th run of a scan begins whose data is at `at`, `most` of them
/// or fewer: a file can hold more markers than its picture has rows, and a list of
/// them all may take more than the picture.
pub fn runs(data: &[u8], at: usize, each: usize, most: usize) -> Vec<usize> {
    let mut starts = vec![at];
    let mut next = Some(at);
    let mut n = 0;
    while let Some(at) = next.filter(|_| starts.len() < most) {
        next = next_run(data, at);
        n += 1;
        starts.extend(next.filter(|_| n % each == 0));
    }
    starts
}

impl Walk {
    pub fn new() -> Walk {
        Walk { at: 2, frame: None, own: [0; 5], restart: 0, transform: 0, tables: Vec::new(), large: None }
    }

    /// The same once more, to go on from there: without what the tables hold.
    pub fn again(&self) -> Walk {
        let tables = self.tables.iter().map(|t| (t.0, t.1, Vec::new())).collect();
        Walk { frame: self.frame.clone(), tables, ..*self }
    }

    /// The next scan; None: the file has no more.
    pub fn next_scan(&mut self, data: &[u8]) -> Result<Option<Said>, Stop> {
        const SHORT: Stop = Stop::Broken("a marker is cut short");
        loop {
            let Some((at, code)) = marker(data, self.at) else { return Ok(None) };
            self.at = at + 2;
            match code {
                0xD9 => return Ok(None),
                0xD0..=0xD8 => continue, // (they have no content)
                _ => {}
            }
            let len = number(data.get(self.at..self.at + 2).ok_or(SHORT)?);
            let body = data.get(self.at + 2..self.at + len).filter(|_| len >= 2).ok_or(SHORT)?;
            self.at += len;
            match code {
                0xF7 if self.frame.is_none() => self.frame = Some(frame(body)?),
                0xF7 | 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                    return Err(Stop::Broken("the file holds another kind of picture too"));
                }
                0xF8 => self.extension(body)?,
                0xDD => self.restart = number(&body[..body.len().min(4)]),
                0xE8 if body.len() == 5 && body.starts_with(b"mrfx") => self.transform = body[4],
                0xDA => return self.scan(body).map(Some),
                _ => {}
            }
        }
    }

    /// LSE: the parameters, tables and sizes that JPEG-LS has more than JPEG.
    fn extension(&mut self, body: &[u8]) -> Result<(), Stop> {
        const SHORT: Stop = Stop::Broken("its parameters are cut short");
        match body {
            [1, five @ ..] if five.len() >= 10 => {
                for (own, two) in self.own.iter_mut().zip(five.as_chunks::<2>().0) {
                    *own = u16::from_be_bytes(*two) as i32;
                }
            }
            [2, number, wide, entries @ ..] => {
                self.tables.retain(|t| t.0 != *number);
                self.tables.push((*number, *wide as usize, room::copied(entries).map_err(no_memory)?));
            }
            // (More of a table that is too long for one marker.)
            [3, number, _, entries @ ..] => match self.tables.iter_mut().find(|t| t.0 == *number) {
                Some(t) => {
                    room::more(&mut t.2, entries.len()).map_err(no_memory)?;
                    t.2.extend(entries)
                }
                None => return Err(SHORT),
            },
            [4, wide, sides @ ..] if (1..=4).contains(wide) && sides.len() >= 2 * *wide as usize => {
                let (h, w) = sides.split_at(*wide as usize);
                self.large = Some((number(&w[..*wide as usize]), number(h)));
            }
            _ => return Err(SHORT),
        }
        Ok(())
    }

    /// SOS.
    fn scan(&mut self, body: &[u8]) -> Result<Said, Stop> {
        const SHORT: Stop = Stop::Broken("a scan's header makes no sense");
        let frame = self.frame.as_mut().ok_or(Stop::Broken("a scan comes before the picture's size"))?;
        if let Some((w, h)) = self.large.take() {
            (frame.width, frame.height) = (w.max(frame.width), h.max(frame.height));
        }
        if frame.width == 0 || frame.height == 0 {
            return Err(Stop::Broken("the picture has no pixels"));
        }
        let (&n, rest) = body.split_first().ok_or(SHORT)?;
        let n = n as usize;
        if !(1..=4).contains(&n) || rest.len() < 2 * n + 3 {
            return Err(SHORT);
        }
        let mut parts: Vec<(usize, u8)> = Vec::new();
        for &[name, table] in &rest[..2 * n].as_chunks::<2>().0[..n] {
            let part = frame.names.iter().position(|&c| c == name).ok_or(SHORT)?;
            if parts.iter().any(|p| p.0 == part) {
                return Err(SHORT);
            }
            parts.push((part, table));
        }
        let (near, mixed) = (rest[2 * n] as i32, rest[2 * n + 1]);
        let mixed = match mixed {
            0..=2 if n == 1 => Mixed::ByLine,
            1 => Mixed::ByLine,
            2 => Mixed::BySample,
            _ => return Err(SHORT),
        };
        let coding = self.coding(frame_most(self.frame.as_ref()), near)?;
        // The interval is in rows, as CharLS has it. A writer that took it for
        // one in pixels says so by the number.
        let width = self.frame.as_ref().map_or(1, |f| f.width);
        let height = self.frame.as_ref().map_or(1, |f| f.height);
        let restart = if self.restart >= height && self.restart % width == 0 { self.restart / width } else { self.restart };
        Ok(Said { at: self.at, parts, mixed, coding, restart: if restart >= height { 0 } else { restart } })
    }

    /// The scan's parameters: the file's own, else those of the standard.
    fn coding(&self, most: i32, near: i32) -> Result<Coding, Stop> {
        const WRONG: Stop = Stop::Broken("its parameters make no sense");
        let [own, t1, t2, t3, reset] = self.own;
        if own > most || near > (most / 2).min(255) {
            return Err(WRONG);
        }
        let most = if own > 0 { own } else { most };
        if near > most / 2 {
            return Err(WRONG);
        }
        let usual = Coding::new(most, near);
        let [u1, u2, u3] = usual.steps;
        let or = |v: i32, usual: i32| if v > 0 { v } else { usual };
        let steps = [or(t1, u1), or(t2, u2), or(t3, u3)];
        let reset = or(reset, usual.reset);
        if steps[0] <= near || steps[1] < steps[0] || steps[2] < steps[1] || steps[2] > most.max(u3) || reset < 3 {
            return Err(WRONG);
        }
        Ok(Coding::own(most, near, steps, reset))
    }
}

fn frame_most(frame: Option<&Frame>) -> i32 {
    frame.map_or(1, |f| (1 << f.depth) - 1)
}

/// SOF55.
fn frame(body: &[u8]) -> Result<Frame, Stop> {
    const WRONG: Stop = Stop::Broken("the picture's header makes no sense");
    let (fixed, parts) = body.split_at_checked(6).ok_or(WRONG)?;
    let n = fixed[5] as usize;
    let parts = parts.as_chunks::<3>().0.get(..n).filter(|p| !p.is_empty()).ok_or(WRONG)?;
    let depth = fixed[0] as u32;
    if !(2..=16).contains(&depth) {
        return Err(WRONG);
    }
    if parts.iter().any(|p| p[1] != parts[0][1]) {
        return Err(Stop::Unread("unevenly sampled JPEG-LS"));
    }
    Ok(Frame { width: number(&fixed[3..5]), height: number(&fixed[1..3]), depth, names: parts.iter().map(|p| p[0]).collect() })
}
