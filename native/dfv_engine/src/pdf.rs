//! PDF pages (PHASE6_DESIGN 5.3, F18), one at a time (`How::page`), by hayro.
//!
//! `doc.rs` opens the file and keeps it, with the threads that draw its pages;
//! `page.rs` looks what a page is, and draws it.
//!
//! Most pages are drawings: they have a size on paper and no pixels, and are
//! drawn as an SVG is, at the size asked for or as large as the window
//! (`sizeless.rs`), on white. But a page that is one photo and nothing else, as
//! scanners and this program write them, is that photo, with its own pixels: a
//! JPEG read by the readers of JPEG files, anything else as it was put in.
//! Nothing in a PDF is run, and nothing it points to is fetched.

use std::path::Path;
use std::sync::atomic::AtomicI32;
use std::sync::Arc;

use crate::budget::Budget;
use crate::error::{Error, ErrorKind};
use crate::how::{self, How};
use crate::jpeg;
use crate::mapped::Mapped;
use crate::messages;
use crate::planner::Planned;
use crate::sink::upright_size;
use crate::sizeless::{self, size_at, Draws, Sizeless, MAX_SIDE};
use crate::sniff::Kind;
use crate::store::{Header, Plan, RowsDone, Whole};
use crate::svg::{on_page, sized};
use crate::work::{spread, workers_for_in, COPY_BYTES};

mod doc;
mod page;

use doc::Doc;
use page::{Found, Is, Jpeg, Photo, View};

/// The kind is opened, listed and offered.
pub const READY: bool = true;

/// Page `how::asked().page` of the document. `Ok(None)`: not a PDF.
pub(crate) fn plan(path: &Path, kind: Kind, budget: Budget) -> Result<Option<Planned>, Error> {
    if kind != Kind::Pdf {
        return Ok(None);
    }
    let mut header = Header::new(path, kind);
    let (asked, room) = (how::asked(), sizeless::room());
    let doc = doc::of(&header.file, budget)?;
    header.pages = doc.pages;
    if asked.page >= doc.pages {
        return Err(how::no_such_page(asked.page, doc.pages));
    }
    let found = page::look(&doc, asked.page, budget)?;
    header.beside = found.more;
    match found.is {
        Is::Photo(photo) => as_photo(header, &doc, asked.page, photo, budget).map(Some),
        Is::Drawn { ppi } => {
            let own = own_size(&found, ppi)?;
            (header.width, header.height, header.ppi) = (own.size.0, own.size.1, Some(own.ppi));
            header.drawn = true;
            header.how = "PDF via hayro".to_string();
            let page = Page { doc, number: asked.page, paper: found.paper, own: own.size };
            let view = match sizeless::asked(own.size, room.as_ref(), budget) {
                Some(scale) => {
                    let (width, height) = size_at(own.size, scale);
                    header.sizeless = Some(Sizeless { scale, by: Arc::new(page.clone()) });
                    page.all_at((width, height))
                }
                None => {
                    let view = page.view_of(asked)?;
                    (header.width, header.height) = (view.width, view.height);
                    view
                }
            };
            let drawn = DrawnPage { page, view, ram: budget.ram };
            Ok(Some((header, Plan::Whole { decode: Box::new(drawn), scratch: 0 })))
        }
    }
}

struct Own {
    size: (u32, u32),
    ppi: f64,
}

/// The size in pixels of a page `ppi` of them an inch: fewer for one the size of a wall.
fn own_size(found: &Found, ppi: f64) -> Result<Own, Error> {
    /// (A drawing has no more to show than that; whoever wants more asks for a size.)
    const MOST: f64 = 100e6;
    let inches = found.paper.map(|side| side * found.unit / 72.0);
    let ppi = ppi.min(MAX_SIDE as f64 / inches[0].max(inches[1])).min((MOST / (inches[0] * inches[1])).sqrt());
    let [w, h] = inches.map(|side| ((side * ppi).round() as u32).max(1));
    Ok(Own { size: sized(w, h)?, ppi })
}

/// A page that is drawn.
#[derive(Clone)]
struct Page {
    doc: Arc<Doc>,
    number: u32,
    /// Its size, upright, in its own units.
    paper: [f64; 2],
    /// Its size in pixels, `Header::width` and `height`.
    own: (u32, u32),
}

impl Page {
    /// All of it, `width` x `height` pixels big.
    fn all_at(&self, (width, height): (u32, u32)) -> View {
        let [w, h] = self.paper;
        View { sx: width as f64 / w, sy: height as f64 / h, x: 0.0, y: 0.0, width, height }
    }

    /// What `how` asks for.
    fn view_of(&self, how: How) -> Result<View, Error> {
        let Some(size) = how.size else { return Ok(self.all_at(self.own)) };
        let (width, height) = sized(size.0, size.1)?;
        let Some([left, top, wide, high]) = how.part else { return Ok(self.all_at((width, height))) };
        let (x, y) = (width as f64 / wide, height as f64 / high);
        let whole = self.all_at(self.own);
        Ok(View { sx: whole.sx * x, sy: whole.sy * y, x: left * x, y: top * y, width, height })
    }

    /// Draws `view` into `rgb`, telling `done` how many rows are.
    fn draw(&self, view: View, ram: u64, rgb: &mut [u8], stop: &AtomicI32, done: &dyn Fn(u32)) -> Result<Option<String>, Error> {
        let row = view.width as usize * 3;
        if rgb.len() != row * view.height as usize {
            return Err(Error::internal("the page and the frame differ in size"));
        }
        page::draw(&self.doc, self.number, view, ram, stop, |y0, rgba| {
            let from = y0 as usize * row;
            on_page(rgba, &mut rgb[from..from + rgba.len() / 4 * 3]);
            done(y0 + (rgba.len() / 4 / view.width as usize) as u32);
        })
    }
}

impl Draws for Page {
    fn draw(&self, scale: f64, part: [u32; 4], budget: Budget, stop: &AtomicI32) -> Result<Vec<u8>, Error> {
        let [x0, y0, x1, y1] = part;
        if x1 <= x0 || y1 <= y0 || (x1 - x0).max(y1 - y0) > MAX_SIDE {
            return Err(Error::internal("a part of no size"));
        }
        let (width, height) = (x1 - x0, y1 - y0);
        let view = View { x: x0 as f64, y: y0 as f64, width, height, ..self.all_at(size_at(self.own, scale)) };
        let mut rgb = crate::rare::zeroed(width as usize * height as usize * 3).map_err(|_| no_memory())?;
        Page::draw(self, view, budget.ram, &mut rgb, stop, &|_| {})?;
        Ok(rgb)
    }

    fn holds(&self) -> u64 {
        self.doc.holds
    }
}

struct DrawnPage {
    page: Page,
    view: View,
    ram: u64,
}

impl Whole for DrawnPage {
    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, _workers: usize) -> Result<Option<String>, Error> {
        self.page.draw(self.view, self.ram, out, cancel, &|_| {})
    }

    fn decode_marking(&self, out: &mut [u8], cancel: &AtomicI32, _workers: usize, rows: &dyn RowsDone) -> Result<Option<String>, Error> {
        self.page.draw(self.view, self.ram, out, cancel, &|upto| rows.rows_done(upto))
    }

    fn holds(&self) -> u64 {
        self.page.doc.holds + page::STRIPS
    }
}

/// The plan of a page that is one photo.
fn as_photo(mut header: Header, doc: &Arc<Doc>, number: u32, mut photo: Photo, budget: Budget) -> Result<Planned, Error> {
    let ppi = Some(photo.ppi);
    if let Some(jpeg) = photo.jpeg.take() {
        match as_jpeg(header.clone(), doc, jpeg, &photo, budget) {
            Ok(Some((mut header, plan))) => {
                header.ppi = ppi;
                header.how = format!("PDF, a photo: {}", header.how);
                return Ok((header, plan));
            }
            Err(e) if !matches!(e.kind, ErrorKind::Damaged | ErrorKind::Unreadable) => return Err(e),
            // (One that isn't as the PDF says: as any other picture in it, then.)
            _ => {}
        }
    }
    (header.width, header.height) = upright_size(photo.turn, photo.width, photo.height);
    header.turn = photo.turn;
    header.ppi = ppi;
    // (hayro turns four inks into sRGB, and what isn't grey or RGB.)
    header.icc = photo.icc.take().filter(|_| matches!(photo.bands, 1 | 3));
    header.bits = photo.bits;
    header.grey = photo.grey;
    header.how = "PDF, a photo: hayro".to_string();
    // (Unpacked, and once more in colour where its colours need it.)
    let scratch = photo.width as u128 * photo.height as u128 * if photo.plain { 3 } else { 6 };
    crate::store::whole_fits(&header, scratch, budget)?;
    let whole = PhotoPage { doc: doc.clone(), number, size: (photo.width, photo.height), plain: photo.plain, ram: budget.ram };
    Ok((header, Plan::Whole { decode: Box::new(whole), scratch }))
}

/// The plan of a JPEG in the document, as of one in a file of its own; None: the
/// PDF says something else of it than it does.
fn as_jpeg(header: Header, doc: &Doc, jpeg: Jpeg, photo: &Photo, budget: Budget) -> Result<Option<Planned>, Error> {
    let data = match jpeg {
        // (Mapped again: this one then goes when the picture does.)
        Jpeg::In(place) if doc.mapped => Mapped::open_range(&header.file, place.start as u64, place.len() as u64, budget.ram, "PDF")?,
        Jpeg::In(place) => Mapped::from_vec(copied(&doc.bytes()[place])?),
        Jpeg::Own(data) => Mapped::from_vec(data),
    };
    let data = Arc::new(data);
    let mut walk = jpeg::segments::read_header(&data);
    let Ok(said) = &mut walk else { return Ok(None) };
    let same = |f: &jpeg::segments::FrameInfo| (f.width as u32, f.height as u32, f.bands) == (photo.width, photo.height, photo.bands);
    // (Four inks: an Adobe JPEG has them the other way round, and the PDF is to say so.)
    if !said.frame.as_ref().is_some_and(same) || photo.bands == 4 && said.facts.adobe_transform.is_some() != photo.inverted {
        return Ok(None);
    }
    said.facts.turn = photo.turn;
    said.facts.icc = photo.icc.clone();
    if let Some(planned) = jpeg::parallel::plan_parallel_from(header.clone(), data.clone(), &walk)? {
        return Ok(Some(planned));
    }
    jpeg::whole::plan_whole_from(header, data, walk, None).map(Some)
}

fn copied(data: &[u8]) -> Result<Vec<u8>, Error> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(data.len()).map_err(|_| no_memory())?;
    copy.extend_from_slice(data);
    Ok(copy)
}

fn no_memory() -> Error {
    Error::memory(messages::NO_MEMORY_TO_READ)
}

/// A photo that is no JPEG.
struct PhotoPage {
    doc: Arc<Doc>,
    number: u32,
    /// As it is in the file.
    size: (u32, u32),
    /// `Photo::plain`.
    plain: bool,
    ram: u64,
}

impl Whole for PhotoPage {
    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        let (samples, bands) = page::pixels(&self.doc, self.number, self.size, self.plain, self.ram, cancel)?;
        let len = out.len();
        // (What is missing of a damaged one stays white.)
        let there = (samples.len() / bands * 3).min(len);
        let (rows, missing) = out.split_at_mut(there);
        const PIECE: usize = 1 << 20;
        let parts: Vec<_> = rows.chunks_mut(3 * PIECE).zip(samples.chunks(bands * PIECE)).map(std::sync::Mutex::new).collect();
        spread(parts.len(), workers_for_in(len, COPY_BYTES, workers), |i| {
            let (to, from) = &mut *parts[i].lock().unwrap_or_else(|p| p.into_inner());
            match bands {
                3 => to.copy_from_slice(from),
                _ => to.chunks_exact_mut(3).zip(from.iter()).for_each(|(to, v)| to.fill(*v)),
            }
        });
        drop(parts);
        missing.fill(255);
        Ok((there < len).then(|| messages::DAMAGED_PART.to_string()))
    }

    fn holds(&self) -> u64 {
        self.doc.holds
    }
}
