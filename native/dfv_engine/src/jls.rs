//! JPEG-LS (ITU-T T.87, ISO/IEC 14495-1; PHASE6_DESIGN 5.3 and 6.1, F13),
//! written from the standard: 2 to 16 bits, lossless and near-lossless, any
//! number of components in one scan or several, mixed by row or by pixel, with
//! restart markers, parameters and tables of the file's own, and HP's changes of
//! the colours before (`undo`).
//!
//! - `head`: the markers. - `coding`: the parameters, and what is learnt of the
//!   surroundings a sample can have. - `scan`: the reader. - `write`: the writer
//!   (`export/extra/jls.rs` makes files with it).
//!
//! A scan is one chain from its first sample to its last. But scans are read side
//! by side, and so are the runs of rows between two restart markers. Rows are
//! shown as they come: a thread always takes on the piece whose next row is the
//! highest (`Pieces`), so that the picture grows from the top.

pub(crate) mod coding;
mod head;
mod scan;
pub(crate) mod write;

use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicI32, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use self::head::{Frame, Said, Stop, Walk};
use self::scan::{Broken, Scan, Tables};
use crate::budget::Budget;
use crate::error::{Error, ErrorKind};
use crate::mapped::Mapped;
use crate::messages;
use crate::paths::long_path;
use crate::rich::{More, Picture, Samples};
use crate::room;
use crate::sniff::Kind;
use crate::store::{Header, Plan, RowsDone, Whole};
use crate::work::run_tasks;
use crate::BAND;

pub const READY: bool = true;

/// How messages name the file.
const NAME: &str = "JPEG-LS";
/// `Header::how`.
pub(crate) const HOW: &str = "JPEG-LS via imagecodecs";

/// The plan for a JPEG-LS file: its header here, the pixels at load.
pub(crate) fn plan(mut header: Header, budget: Budget) -> Result<(Header, Plan), Error> {
    let whole = JlsWhole::open(&header.file, budget, false)?;
    (header.width, header.height) = (whole.frame.width as u32, whole.frame.height as u32);
    (header.bits, header.grey) = (whole.look.bits, whole.look.grey);
    (header.icc, header.ppi) = whole.said_besides();
    let more = More { alpha: false, bits: 16, brightened: false, measured: Some(false) };
    header.more = (header.bits > 8).then_some(more);
    header.band_h = BAND;
    header.how = HOW.to_string();
    let scratch = whole.each() as u128;
    Ok((header, Plan::Whole { decode: Box::new(whole), scratch }))
}

/// The picture with all its bits (`rich::read::read`): None when it has 8 or
/// fewer, or isn't whole.
pub(crate) fn rich(path: &Path, budget: Budget, cancel: &AtomicI32) -> Result<Option<Picture>, Error> {
    let whole = JlsWhole::open(&long_path(path), budget, true)?;
    if !whole.look.deep {
        return Ok(None);
    }
    let size = (whole.frame.width as u32, whole.frame.height as u32);
    let work = whole.each() as u64 + whole.holds();
    let mut picture = crate::rich::read::blank(Kind::JpegLs, 1, size, false, 16, work, budget)?;
    let Samples::U16(samples) = &mut picture.samples else { return Ok(None) };
    // SAFETY: room for three 16-bit samples a pixel.
    let lost = unsafe { whole.decode_to(samples.as_mut_ptr().cast(), cancel, budget.workers, &NoRows) }?;
    Ok(lost.why.is_none().then_some(picture))
}

/// The samples of a JPEG-LS that lies in a file of another kind (DICOM), as they are
/// stored: a pixel's `parts` together in `out`, each in as many bytes as there is room
/// for, one or two, the lower first. Whether all of them are there; an error where none is.
pub(crate) fn samples(data: &[u8], (width, height): (usize, usize), parts: usize, out: &mut [u8]) -> Result<bool, &'static str> {
    const NONE: &str = "the JPEG-LS in it is damaged";
    let stopped = |stop| match stop {
        Stop::Broken(why) => why,
        Stop::Unread(_) => "a JPEG-LS of a kind that isn't read",
        Stop::NoMemory => NONE,
    };
    let mut walk = Walk::new();
    let mut next = walk.next_scan(data).map_err(stopped)?;
    let (Some(_), Some(frame)) = (&next, &walk.frame) else { return Err(NONE) };
    let (depth, bytes) = (frame.depth, out.len() / (width * height * parts));
    if (frame.width, frame.height, frame.names.len()) != (width, height, parts) || depth as usize > 8 * bytes {
        return Err("the JPEG-LS in it is of another size than it says");
    }
    let (mut whole, mut any, mut missing) = (true, false, Vec::from_iter(0..parts));
    while let Some(said) = next {
        // (One that comes twice is not read twice.)
        if said.parts.iter().any(|p| missing.contains(&p.0)) {
            missing.retain(|part| said.parts.iter().all(|p| p.0 != *part));
            // (What a refusal is called here is no matter: `work::unless_no_memory` knows of it.)
            let tables = Tables::new(said.coding).map_err(|_| NONE)?;
            let mut scan = Scan::new(said.coding, said.mixed, said.parts.len(), width, said.at).map_err(|_| NONE)?;
            scan.ready().map_err(|_| NONE)?;
            let mut run = said.at;
            for (y, row) in out.chunks_exact_mut(width * parts * bytes).enumerate() {
                if said.restart > 0 && y > 0 && y % said.restart == 0 {
                    whole &= !scan.more_behind(data);
                    let Some(at) = head::next_run(data, run) else {
                        whole = false;
                        break;
                    };
                    run = at;
                    scan.restart(at);
                }
                if scan.row(data, &tables).is_err() {
                    whole = false;
                    break;
                }
                any = true;
                for (i, &(part, _)) in said.parts.iter().enumerate() {
                    let (from, step) = scan.part(i);
                    let from = from.iter().step_by(step);
                    if bytes == 1 {
                        row[part..].iter_mut().step_by(parts).zip(from).for_each(|(to, v)| *to = *v as u8);
                    } else {
                        row.as_chunks_mut::<2>().0[part..].iter_mut().step_by(parts).zip(from).for_each(|(to, v)| *to = v.to_le_bytes());
                    }
                }
            }
            whole = whole && !scan.more_behind(data);
        }
        next = if missing.is_empty() { None } else { walk.next_scan(data).unwrap_or(None) };
    }
    if !any {
        return Err(NONE);
    }
    // (HP's changes of the colours.)
    if walk.transform > 0 && parts == 3 {
        if walk.transform > 3 {
            return Err("a JPEG-LS of a kind that isn't read");
        }
        for px in out.chunks_exact_mut(3 * bytes) {
            let was = [0, 1, 2].map(|i| if bytes == 1 { px[i] as u16 } else { u16::from_le_bytes([px[2 * i], px[2 * i + 1]]) });
            let back = undo(walk.transform, depth, was);
            px.chunks_exact_mut(bytes).zip(back).for_each(|(to, v)| to.copy_from_slice(&v.to_le_bytes()[..bytes]));
        }
    }
    Ok(whole && missing.is_empty())
}

fn unreadable(why: &str) -> Error {
    let said = [format!("this viewer's JPEG-LS reader: {why}")];
    Error::unreadable(messages::unreadable_kind(Some(NAME)), said).final_()
}

/// The answer to a sound file that isn't read.
fn unread(variety: &str) -> Error {
    Error::unreadable(messages::dropped_kind(NAME, variety), Vec::<String>::new()).final_()
}

// ---- how it is shown -----------------------------------------------------------------------

/// What becomes of the samples.
struct Look {
    /// Bits of a sample as it is shown.
    bits: u8,
    /// Bits of a sample as it is stored, the change of the colours to be undone.
    depth: u32,
    transform: u8,
    /// The components shown: the first three as red, green and blue, or the first.
    parts: usize,
    grey: bool,
    /// Three samples of 16 bits a pixel, not of 8.
    deep: bool,
    /// What is shown as red, green and blue for each value of the component; None:
    /// the value's highest 8 bits.
    values: [Option<Vec<u16>>; 3],
}

impl Look {
    /// One component is grey, three are red, green and blue. JPEG-LS has no word
    /// for what others are: of two the first is shown, of four and more the first
    /// three, as Python does. `deep`: in 16 bits, if it has more than 8.
    fn new(frame: &Frame, walk: &Walk, first: &Said, deep: bool) -> Result<Look, Error> {
        let depth = frame.depth;
        let most = (1u32 << depth) - 1;
        let looked_up = first.parts.iter().any(|p| p.1 > 0);
        let parts = if frame.names.len() > 2 { 3 } else { 1 };
        let deep = deep && depth > 8 && !looked_up;
        let mut look = Look { bits: depth as u8, depth, transform: 0, parts, grey: parts == 1, deep, values: [None, None, None] };
        for (i, values) in look.values.iter_mut().enumerate() {
            let number = first.parts.iter().find(|p| p.0 == i.min(parts - 1)).map_or(0, |p| p.1);
            // An entry's bytes, of which the first is shown, and the entries.
            let (wide, entries) = match walk.tables.iter().find(|t| number > 0 && t.0 == number) {
                Some((_, wide @ (1 | 2), entries)) => (*wide, &entries[..]),
                // (The component's values stand for colours.)
                Some((_, 3, entries)) if frame.names.len() == 1 => {
                    look.grey = false;
                    (3, entries.get(i..).unwrap_or(&[]))
                }
                Some(_) => return Err(unread("indexed JPEG-LS")),
                None => {
                    // Few bits are spread over all the greys, as for the other kinds.
                    let all = if deep { 65535 } else { 255 };
                    let round = if deep { most / 2 } else { 0 };
                    if deep || depth < 8 {
                        *values = Some(room::collected(most as usize + 1, (0..=most).map(|v| ((v * all + round) / most) as u16))?);
                    }
                    continue;
                }
            };
            look.bits = if wide == 2 { 16 } else { 8 };
            let mut bytes: Vec<u16> = room::collected(most as usize + 1, entries.iter().step_by(wide).map(|&b| b as u16))?;
            bytes.resize(most as usize + 1, 0);
            *values = Some(bytes);
        }
        if walk.transform > 0 && frame.names.len() == 3 {
            if walk.transform > 3 || first.parts.len() < 3 {
                return Err(unread("specially coloured JPEG-LS"));
            }
            look.transform = walk.transform;
        }
        Ok(look)
    }
}

/// Red, green and blue as they were before one of HP's three changes: green was
/// taken from the others, and in the second and third they from each other.
fn undo(transform: u8, depth: u32, colour: [u16; 3]) -> [u16; 3] {
    let (all, half) = ((1 << depth) - 1, 1 << (depth - 1));
    let [r, g, b] = colour.map(i32::from);
    let colour = match transform {
        1 => [r + g - half, g, b + g - half],
        2 => {
            let red = (r + g - half) & all;
            [red, g, b + ((red + g) >> 1) - half]
        }
        _ => {
            let green = (r - ((b + g) >> 2) + (half >> 1)) & all;
            [b + green - half, green, g + green - half]
        }
    };
    colour.map(|v| (v & all) as u16)
}

/// The picture, three samples a pixel (of 16 bits where the look is `deep`),
/// whose rows several threads write to, each other samples.
struct Canvas {
    out: *mut u8,
    width: usize,
    height: usize,
}

// SAFETY: `read_row` writes only through raw pointers, and no two threads write
// the same component of a row.
unsafe impl Sync for Canvas {}

/// A scan on its way, and room for a row's colours.
struct Live {
    scan: Scan,
    /// Where the run of rows begins that is being read; None: the scan has ended.
    run: Option<usize>,
    colours: [Vec<u16>; 3],
}

impl Live {
    /// Room for what rows take, before the first and after `rest`.
    fn ready(&mut self, look: &Look, width: usize) -> Result<(), Error> {
        for c in self.colours.iter_mut().filter(|_| look.transform > 0) {
            room::more(c, width.saturating_sub(c.len()))?;
        }
        self.scan.ready()
    }

    /// Give that back, a quarter of it is left (`big` holds many).
    fn rest(&mut self) {
        self.scan.rest();
        self.colours = Default::default();
    }
}

/// A grey row as red, green and blue, 16 pixels at once: with new CPUs' ways to
/// mix bytes that takes no longer than writing the row does.
#[inline(always)]
fn three_of_each(row: &mut [u8], grey: &[u16], shift: u32) {
    let ((to, last), (from, rest)) = (row.as_chunks_mut::<48>(), grey.as_chunks::<16>());
    for (to, from) in to.iter_mut().zip(from) {
        let from = from.map(|v| (v >> shift) as u8);
        *to = std::array::from_fn(|i| from[i / 3]);
    }
    last.as_chunks_mut::<3>().0.iter_mut().zip(rest).for_each(|(px, &v)| *px = [(v >> shift) as u8; 3]);
}

/// Put what is shown of the row just read into row `y`. `parts`: the scan's
/// components.
///
/// # Safety
/// Nobody else writes, or reads, these components of the row.
unsafe fn show(live: &mut Live, parts: &[(usize, u8)], look: &Look, canvas: &Canvas, y: usize) {
    let Live { scan, colours, .. } = live;
    assert!(y < canvas.height);
    // SAFETY: a row of the picture, as just checked.
    let row = unsafe { canvas.out.add((y * canvas.width * 3) << look.deep as usize) };
    // The samples for red, green and blue, and how far apart they are.
    let place = |part: usize| parts.iter().position(|p| p.0 == part.min(look.parts - 1)).map(|j| scan.part(j));
    let mut from = [0, 1, 2].map(place);
    if let (1.., [Some((r, n)), Some((g, _)), Some((b, _))]) = (look.transform, from) {
        colours.iter_mut().for_each(Vec::clear);
        for ((&r, &g), &b) in r.iter().step_by(n).zip(g.iter().step_by(n)).zip(b.iter().step_by(n)) {
            let back = undo(look.transform, look.depth, [r, g, b]);
            colours.iter_mut().zip(back).for_each(|(c, v)| c.push(v));
        }
        from = colours.each_ref().map(|c| Some((&c[..], 1)));
    }
    let shift = look.depth.saturating_sub(8);
    if look.values.iter().all(Option::is_none) {
        // The common ones, many pixels at once: grey, and colours as they lie there.
        let next = |i: usize| parts.get(i).is_some_and(|p| p.0 == i);
        match from {
            [Some((grey, 1)), ..] if look.parts == 1 => {
                // SAFETY: a row of the picture, and nobody else has any of its samples.
                let row = unsafe { std::slice::from_raw_parts_mut(row, canvas.width * 3) };
                #[cfg(target_arch = "x86_64")]
                if coding::new_cpu() {
                    #[target_feature(enable = "avx2,bmi1,bmi2,lzcnt")]
                    unsafe fn new(row: &mut [u8], grey: &[u16], shift: u32) {
                        three_of_each(row, grey, shift)
                    }
                    // SAFETY: the CPU has all that.
                    return unsafe { new(row, grey, shift) };
                }
                return three_of_each(row, grey, shift);
            }
            [Some((all, 3)), ..] if look.parts == 3 && (0..3).all(next) => {
                // SAFETY: as above, all three being in this scan.
                let row = unsafe { std::slice::from_raw_parts_mut(row, canvas.width * 3) };
                row.iter_mut().zip(all).for_each(|(to, &v)| *to = (v >> shift) as u8);
                return;
            }
            _ => {}
        }
    }
    for (i, samples) in from.iter().enumerate() {
        let Some((samples, n)) = samples else { continue };
        let samples = samples.iter().step_by(*n).enumerate();
        // SAFETY: a row has as many samples as the picture is wide, and other
        // threads write the other two of a pixel, if any.
        unsafe {
            match &look.values[i] {
                None => samples.for_each(|(x, &v)| row.add(3 * x + i).write((v >> shift) as u8)),
                Some(shown) if look.deep => samples.for_each(|(x, &v)| row.cast::<u16>().add(3 * x + i).write(shown[v as usize])),
                Some(shown) => samples.for_each(|(x, &v)| row.add(3 * x + i).write(shown[v as usize] as u8)),
            }
        }
    }
}

// ---- the load ------------------------------------------------------------------------------

/// A JPEG-LS file to decode at load.
struct JlsWhole {
    data: Arc<Mapped>,
    /// Behind the first scan's header.
    walk: Walk,
    first: Said,
    frame: Frame,
    look: Look,
}

/// Holds a `RowsDone` that is not told anything (a plain `decode`).
struct NoRows;

impl RowsDone for NoRows {
    fn rows_done(&self, _upto: u32) {}
    fn again(&self) {}
}

/// What could not be read. (No list: a file can have a hole in every other row.)
#[derive(Default)]
struct Lost {
    why: Option<Broken>,
    /// The rows that the first component lacks.
    first: usize,
    /// A bit for each row that lacks green or blue; empty: none does.
    grey: Vec<u8>,
}

impl Lost {
    /// The components `parts` lack these rows (none where it is not known which are
    /// wrong), of a picture of `height`.
    fn add(&mut self, parts: impl Iterator<Item = usize>, rows: Range<usize>, height: usize, why: Broken) -> Result<(), Error> {
        if self.why != Some(Broken::Wrong) {
            self.why = Some(why);
        }
        for part in parts {
            if part == 0 {
                self.first += rows.len();
            } else if part < 3 && !rows.is_empty() {
                if self.grey.is_empty() {
                    self.grey = room::filled(height.div_ceil(8))?;
                }
                rows.clone().for_each(|y| self.grey[y / 8] |= 1 << (y % 8));
            }
        }
        Ok(())
    }
}

/// A scan that has something to show, and what it is read by.
struct Shown {
    said: Said,
    /// The rows of a piece (all where nothing begins anew), and where the first run
    /// of each begins.
    step: usize,
    runs: Vec<usize>,
    tables: Tables,
}

impl JlsWhole {
    /// The file, up to its first scan. `deep`: see `Look::new`.
    fn open(file: &Path, budget: Budget, deep: bool) -> Result<JlsWhole, Error> {
        // (`deep`: to be read now.)
        let open = if deep { Mapped::open_all } else { Mapped::open_later };
        let data = open(file, budget.ram, NAME).map_err(|e| match e.kind {
            ErrorKind::Memory => e,
            _ => e.final_(),
        })?;
        JlsWhole::of(Arc::new(data), deep)
    }

    fn of(data: Arc<Mapped>, deep: bool) -> Result<JlsWhole, Error> {
        let mut walk = Walk::new();
        let first = match walk.next_scan(&data) {
            Ok(Some(said)) => said,
            Ok(None) => return Err(Error::damaged(messages::INCOMPLETE)),
            Err(Stop::Broken(why)) => return Err(unreadable(why)),
            Err(Stop::Unread(variety)) => return Err(unread(variety)),
            Err(Stop::NoMemory) => return Err(Error::memory(messages::NO_MEMORY_TO_READ)),
        };
        let frame = walk.frame.clone().ok_or_else(|| Error::internal("a scan without a frame"))?;
        let look = Look::new(&frame, &walk, &first, deep)?;
        let sides = [frame.width, frame.height].map(|side| side as u64);
        // A row takes a bit at least: a few bytes that promise a huge picture are
        // refused before anything is taken for it.
        if (data.len() as u64) < sides[1] / 8 || sides.iter().any(|&side| side > u32::MAX as u64) {
            return Err(Error::damaged(messages::png_size_claim(sides[0], sides[1])));
        }
        Ok(JlsWhole { data, walk, first, frame, look })
    }

    /// The colour profile and the resolution.
    fn said_besides(&self) -> (Option<Vec<u8>>, Option<f64>) {
        let Ok(jpeg) = crate::jpeg::segments::read_header(&self.data) else { return (None, None) };
        let wanted: &[u8; 4] = if self.look.grey { b"GRAY" } else { b"RGB " };
        // (72 is what stands for a file that says nothing.)
        (jpeg.facts.icc.filter(|icc| icc.get(16..20) == Some(wanted)), jpeg.facts.ppi.filter(|&ppi| ppi != 72.0))
    }

    /// The bytes a thread holds.
    fn each(&self) -> usize {
        Scan::holds(self.first.parts.len(), self.frame.width) + 6 * self.frame.width
    }

    /// The scans that have something to show.
    fn scans(&self) -> Result<Vec<Shown>, Error> {
        let mut walk = self.walk.again();
        let mut missing: Vec<usize> = (0..self.look.parts).collect();
        let mut scans = Vec::new();
        let mut next = Some(self.first.clone());
        while let Some(mut said) = next {
            // (One that comes twice is not read twice.)
            if said.parts.iter().any(|p| missing.contains(&p.0)) {
                said.parts.iter_mut().filter(|p| !missing.contains(&p.0)).for_each(|p| p.0 = usize::MAX);
                missing.retain(|part| said.parts.iter().all(|p| p.0 != *part));
                // (As many runs as make a band, so that there are never too many pieces.)
                let (height, each) = (self.frame.height, (BAND as usize).div_ceil(said.restart.max(1)));
                let step = if said.restart > 0 { each * said.restart } else { height };
                let runs = if said.restart > 0 { head::runs(&self.data, said.at, each, height.div_ceil(step)) } else { vec![said.at] };
                scans.push(Shown { step, runs, tables: Tables::new(said.coding)?, said });
            }
            if missing.is_empty() {
                break;
            }
            next = match walk.next_scan(&self.data) {
                Err(Stop::NoMemory) => return Err(Error::memory(messages::NO_MEMORY_TO_READ)),
                next => next.unwrap_or(None),
            };
        }
        Ok(scans)
    }

    /// The start of a scan.
    fn live(&self, Shown { said, runs, .. }: &Shown) -> Result<Live, Error> {
        let scan = Scan::new(said.coding, said.mixed, said.parts.len(), self.frame.width, runs[0])?;
        Ok(Live { scan, run: None, colours: Default::default() })
    }

    /// Read row `y` of `scan`, the next of `live` (or the first of a piece), and put it into that row of `to`,
    /// if there is a canvas. True: data is left behind the last row, so what was read
    /// in front isn't what was written.
    ///
    /// # Safety
    /// As for `show`.
    unsafe fn read_row(&self, scan: &Shown, live: &mut Live, y: usize, to: Option<(&Canvas, usize)>) -> Result<bool, Broken> {
        let Shown { said, step, runs, tables } = scan;
        let begins = |y: usize| said.restart > 0 && y % said.restart == 0;
        if begins(y) {
            live.run = if y % step == 0 { runs.get(y / step).copied() } else { live.run.and_then(|at| head::next_run(&self.data, at)) };
            live.scan.restart(live.run.ok_or(Broken::Short)?);
        }
        live.scan.row(&self.data, tables)?;
        if let Some((canvas, y)) = to {
            // SAFETY: the caller's.
            unsafe { show(live, &said.parts, &self.look, canvas, y) };
        }
        Ok((y + 1 == self.frame.height || begins(y + 1)) && live.scan.more_behind(&self.data))
    }

    /// The picture into `out`; what of it is not there. An error where nothing is.
    ///
    /// # Safety
    /// `out` has room for all of it, as `Canvas` has it.
    unsafe fn decode_to(&self, out: *mut u8, cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<Lost, Error> {
        let (width, height) = (self.frame.width, self.frame.height);
        let scans = self.scans()?;
        let canvas = Canvas { out, width, height };
        let band = BAND as usize;
        let mut pieces = Vec::with_capacity(scans.iter().map(|scan| height.div_ceil(scan.step)).sum());
        for y in 0..height {
            for (scan, Shown { step, .. }) in scans.iter().enumerate().filter(|s| y % s.1.step == 0) {
                pieces.push(Piece { scan, end: height.min(y + step), next: y, start: y, busy: false, live: None });
            }
        }
        let n = pieces.len();
        let pieces = Pieces(Mutex::new((0, pieces)));
        let marks = Marks::new(height, self.look.parts, rows);
        let lost: Mutex<Lost> = Mutex::default();
        let workers = workers.clamp(1, n.max(1));
        let read = |_| {
            while let Some((i, scan, mut y, end, live)) = pieces.take() {
                let (scan, said) = (&scans[scan], &scans[scan].said);
                let mut live = match live {
                    Some(live) => live,
                    None => {
                        let mut live = Box::new(self.live(scan)?);
                        live.ready(&self.look, width)?;
                        live
                    }
                };
                let shown = said.parts.iter().filter(|p| p.0 < self.look.parts).count();
                // A band at a time, or less of a wide picture: a cancel is seen soon.
                let end = end.min(y + band);
                let mut good = y;
                while y < end {
                    if cancel.load(Ordering::Relaxed) != 0 {
                        return Err(Error::cancelled());
                    }
                    let lose = |rows, why| lock(&lost).add(said.parts.iter().map(|p| p.0), rows, height, why);
                    // SAFETY: no other piece has this scan's row `y`.
                    match unsafe { self.read_row(scan, &mut live, y, Some((&canvas, y))) } {
                        Ok(more) => {
                            y += 1;
                            if more {
                                lose(y..y, Broken::Wrong)?;
                            }
                        }
                        Err(why) => {
                            // The rows up to the next restart marker are lost.
                            let next = if said.restart > 0 { (y / said.restart + 1) * said.restart } else { height };
                            marks.landed(good..y, shown);
                            lose(y..next.min(height), why)?;
                            (y, good) = (next.min(height), next.min(height));
                        }
                    }
                }
                marks.landed(good..y, shown);
                pieces.put(i, y, live);
            }
            Ok(())
        };
        run_tasks(workers, workers, cancel, read)?;
        if cancel.load(Ordering::Acquire) != 0 {
            return Err(Error::cancelled());
        }
        let mut lost = lost.into_inner().unwrap_or_else(|p| p.into_inner());
        for part in 0..self.look.parts {
            if scans.iter().all(|scan| scan.said.parts.iter().all(|p| p.0 != part)) {
                lost.add([part].into_iter(), 0..height, height, Broken::Short)?;
            }
        }
        if lost.first >= height {
            return Err(Error::damaged(messages::INCOMPLETE));
        }
        Ok(lost)
    }
}

impl Whole for JlsWhole {
    fn spreads(&self) -> bool {
        self.first.parts.len() < self.look.parts || self.first.restart > 0
    }

    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        self.decode_marking(out, cancel, workers, &NoRows)
    }

    fn decode_marking(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<Option<String>, Error> {
        if out.len() != self.frame.width * self.frame.height * 3 {
            return Err(Error::internal("the frame and the picture differ in size"));
        }
        // SAFETY: it is of that size.
        let lost = unsafe { self.decode_to(out.as_mut_ptr(), cancel, workers, rows) }?;
        // Where only green or blue is missing, red stands for all three.
        for (y, row) in out.chunks_exact_mut(self.frame.width * 3).enumerate() {
            if lost.grey.get(y / 8).is_some_and(|bits| bits >> (y % 8) & 1 > 0) {
                row.as_chunks_mut::<3>().0.iter_mut().for_each(|px| *px = [px[0]; 3]);
            }
        }
        let warning = |why| if why == Broken::Wrong { messages::DAMAGED_PART } else { messages::INCOMPLETE };
        Ok(lost.why.map(|why| warning(why).to_string()))
    }

    fn holds(&self) -> u64 {
        // (Beside the first thread's, which the plan counts.) The pieces, where each
        // begins, and `Lost`.
        let (height, scans) = (self.frame.height as u64, self.look.parts as u64);
        let each = (size_of::<Piece>() + size_of::<usize>()) as u64;
        let lists = scans * each * height.div_ceil(BAND as u64) + height / 8;
        lists + if self.spreads() { 2 * self.each() as u64 } else { 0 }
    }
}

// ---- a few rows at a time ------------------------------------------------------------------

/// A picture too big for the memory (`big`).
pub(crate) struct Few {
    whole: JlsWhole,
    scans: Vec<Shown>,
    workers: usize,
    /// What isn't there or damaged of the rows read so far. 1: something, 2: and what
    /// stands there is wrong.
    lost: AtomicU8,
}

/// Where its next row is. For each scan the state, and whether that is lost up to the
/// next restart marker.
pub(crate) struct Place {
    y: usize,
    scans: Vec<(Live, bool)>,
}

impl Place {
    /// The same once more. (Between two calls of `Few::rows`, after `Live::rest`.)
    pub fn copied(&self) -> Result<Place, Error> {
        let live = |live: &Live| Ok(Live { scan: live.scan.copied()?, run: live.run, colours: Default::default() });
        let scans = self.scans.iter().map(|(of, lost)| live(of).map(|live| (live, *lost)));
        Ok(Place { y: self.y, scans: scans.collect::<Result<_, Error>>()? })
    }
}

impl Few {
    /// None: `wanted` says no to the size, or `JlsWhole` will say why not.
    pub fn open(data: Arc<Mapped>, workers: usize, wanted: impl Fn(usize, usize) -> bool) -> Option<Few> {
        let whole = JlsWhole::of(data, false).ok()?;
        wanted(whole.frame.width, whole.frame.height).then_some(())?;
        let scans = whole.scans().ok()?;
        let all = (0..whole.look.parts).all(|part| scans.iter().any(|scan| scan.said.parts.iter().any(|p| p.0 == part)));
        all.then_some(Few { whole, scans, workers, lost: AtomicU8::new(0) })
    }

    pub fn size(&self) -> (usize, usize) {
        (self.whole.frame.width, self.whole.frame.height)
    }

    /// The bits of a sample, and whether it is grey.
    pub fn look(&self) -> (u8, bool) {
        (self.whole.look.bits, self.whole.look.grey)
    }

    pub fn said_besides(&self) -> (Option<Vec<u8>>, Option<f64>) {
        self.whole.said_besides()
    }

    /// The bytes it takes to read, and those of a `Place`.
    pub fn holds(&self) -> (usize, usize) {
        let (n, w) = (self.scans.len(), self.whole.frame.width);
        let parts: usize = self.scans.iter().map(|scan| scan.said.parts.len()).sum();
        (n * self.whole.each(), n * Scan::holds(0, 0) + 2 * parts * w)
    }

    pub fn start(&self) -> Result<Place, Error> {
        let scans = self.scans.iter().map(|scan| self.whole.live(scan).map(|live| (live, false)));
        Ok(Place { y: 0, scans: scans.collect::<Result<_, Error>>()? })
    }

    /// The next `rows` rows, into `out` if they are wanted.
    pub fn rows(&self, at: &mut Place, rows: usize, mut out: Option<&mut [u8]>, cancel: &AtomicI32) -> Result<(), Error> {
        let row = self.whole.frame.width * 3;
        let canvas = out.as_mut().map(|out| {
            out[..rows * row].fill(0);
            Canvas { out: out.as_mut_ptr(), width: row / 3, height: rows }
        });
        let first = at.y;
        // Rows without green or blue.
        let grey = Mutex::new(Vec::new());
        let scans: Vec<_> = self.scans.iter().zip(at.scans.iter_mut().map(Mutex::new)).collect();
        let read = |i: usize| {
            let (scan, (live, lost)) = (scans[i].0, &mut **lock(&scans[i].1));
            live.ready(&self.whole.look, self.whole.frame.width)?;
            let from = live.scan.at();
            for y in first..first + rows {
                if cancel.load(Ordering::Relaxed) != 0 {
                    return Err(Error::cancelled());
                }
                let begins = scan.said.restart > 0 && y % scan.said.restart == 0;
                if !*lost || begins {
                    // SAFETY: rows of `out`, which each scan has its own components of.
                    let read = unsafe { self.whole.read_row(scan, live, y, canvas.as_ref().map(|c| (c, y - first))) };
                    *lost = read.is_err();
                    let why = if let Err(Broken::Short) = read { 1 } else { 2 * (read != Ok(false)) as u8 };
                    self.lost.fetch_max(why, Ordering::Relaxed);
                }
                if *lost && scan.said.parts.iter().any(|p| p.0 == 0) && y == 0 && scan.said.restart == 0 {
                    return Err(Error::damaged(messages::INCOMPLETE));
                }
                if *lost && scan.said.parts.iter().any(|p| (1..3).contains(&p.0)) {
                    lock(&grey).push(y - first);
                }
            }
            live.rest();
            self.whole.data.release(from, live.scan.at().saturating_sub(from));
            Ok(())
        };
        // Threads of its own, never the pool's: `big` calls this from tasks of the pool
        // and holds a lock meanwhile. Waiting for the pool there, a thread takes on
        // the next band, and that one waits for the lock.
        let (next, failed) = (AtomicUsize::new(0), Mutex::new(None));
        let work = || {
            while let Some(i) = Some(next.fetch_add(1, Ordering::Relaxed)).filter(|&i| i < scans.len()) {
                if let Err(e) = read(i) {
                    *lock(&failed) = Some(e);
                }
            }
        };
        std::thread::scope(|threads| {
            for _ in 1..scans.len().min(self.workers) {
                // (Without the thread its scan is read by the others.)
                let _ = dfv_core::api::room_for_a_helper().and_then(|()| std::thread::Builder::new().name("dfv-scan".into()).spawn_scoped(threads, work));
            }
            work();
        });
        if let Some(e) = failed.into_inner().unwrap_or_else(|p| p.into_inner()) {
            return Err(e);
        }
        drop(scans);
        at.y += rows;
        if let Some(out) = out {
            // Red stands for all three then.
            for y in lock(&grey).iter() {
                out[y * row..(y + 1) * row].as_chunks_mut::<3>().0.iter_mut().for_each(|px| *px = [px[0]; 3]);
            }
        }
        Ok(())
    }

    pub fn warning(&self) -> Option<String> {
        match self.lost.load(Ordering::Relaxed) {
            0 => None,
            1 => Some(messages::INCOMPLETE.to_string()),
            _ => Some(messages::DAMAGED_PART.to_string()),
        }
    }
}

/// Some rows of a scan that are read one after the other.
struct Piece {
    scan: usize,
    start: usize,
    end: usize,
    /// The next row.
    next: usize,
    busy: bool,
    live: Option<Box<Live>>,
}

/// The pieces of the picture, from the top down; before the first number all are
/// read.
struct Pieces(Mutex<(usize, Vec<Piece>)>);

type Taken = (usize, usize, usize, usize, Option<Box<Live>>);

impl Pieces {
    /// The piece whose next row is the highest: its number, its scan, that row, its
    /// end and its state. None: others have all that are left.
    fn take(&self) -> Option<Taken> {
        let mut held = lock(&self.0);
        let (first, pieces) = &mut *held;
        while pieces.get(*first).is_some_and(|p| p.next >= p.end) {
            *first += 1;
        }
        let mut best: Option<usize> = None;
        for (i, p) in pieces.iter().enumerate().skip(*first) {
            if best.is_some_and(|b| p.start >= pieces[b].next) {
                break;
            }
            if !p.busy && p.next < p.end && best.is_none_or(|b| p.next < pieces[b].next) {
                best = Some(i);
            }
        }
        let p = &mut pieces[best?];
        p.busy = true;
        Some((best?, p.scan, p.next, p.end, p.live.take()))
    }

    /// Piece `i` has been read up to row `next`.
    fn put(&self, i: usize, next: usize, live: Box<Live>) {
        let p = &mut lock(&self.0).1[i];
        (p.next, p.busy) = (next, false);
        if next < p.end {
            p.live = Some(live);
        }
    }
}

/// The bands that are done.
struct Marks<'a> {
    height: usize,
    /// Rows still to come in each band, of all components shown.
    left: Vec<AtomicUsize>,
    /// Bands done from the top.
    done: Mutex<usize>,
    rows: &'a dyn RowsDone,
}

impl<'a> Marks<'a> {
    fn new(height: usize, parts: usize, rows: &'a dyn RowsDone) -> Marks<'a> {
        let band = BAND as usize;
        let left = (0..height.div_ceil(band)).map(|b| AtomicUsize::new((height - b * band).min(band) * parts)).collect();
        Marks { height, left, done: Mutex::new(0), rows }
    }

    /// These rows have landed, of `parts` components.
    fn landed(&self, rows: Range<usize>, parts: usize) {
        let band = BAND as usize;
        let mut full = false;
        for b in rows.start / band..rows.end.div_ceil(band) {
            let count = (rows.end.min((b + 1) * band) - rows.start.max(b * band)) * parts;
            full |= count > 0 && self.left[b].fetch_sub(count, Ordering::AcqRel) == count;
        }
        if !full {
            return;
        }
        let mut done = lock(&self.done);
        let from = *done;
        while self.left.get(*done).is_some_and(|left| left.load(Ordering::Acquire) == 0) {
            *done += 1;
        }
        if *done > from {
            self.rows.rows_done((*done * band).min(self.height) as u32);
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(test)]
mod tests;
