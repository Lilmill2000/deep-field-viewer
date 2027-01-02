//! A PNG for the rich road (`rich::read`): its transparency and its 16 bits,
//! by dfv_core (`api::png_decode_rich`), and this app's own files slab by
//! slab on every core. Which file it is, and which way up, is found as the
//! plain road finds it. As there, gAMA and sRGB change nothing, and the
//! profile is the header's.

use std::path::Path;
use std::sync::atomic::AtomicI32;
use std::sync::Mutex;

use dfv_core::api::{self, CoreError, PngInto, PngMore};

use super::{apng, chunks_before_idat, exif_facts, find_slabs, png_decode_threads, SlabInfo};
use crate::budget::Budget;
use crate::error::{Error, ErrorKind};
use crate::mapped::{self, Mapped};
use crate::messages;
use crate::rich::read::{blank, places};
use crate::rich::{More, Picture, Samples};
use crate::sniff::Kind;
use crate::store::Header;
use crate::work::{png_threads, run_tasks, workers_for_in};
use crate::WORK_SHARE;

/// Bytes of the picture a worker reads at least, of a file in slabs.
const WORKER_BYTES: usize = 4 << 20;

/// What `read` gives of a file, as its header says.
pub(super) fn more(data: &[u8]) -> Option<More> {
    let more = api::png_more(data).ok()??;
    Some(More { alpha: more.alpha, bits: if more.sixteen { 16 } else { 8 }, brightened: false, measured: Some(false) })
}

/// As `rich::read`. A damaged file is the Damaged error.
pub(crate) fn read(path: &Path, kind: Kind, budget: Budget, cancel: &AtomicI32) -> Result<Option<Picture>, Error> {
    let file = Header::new(path, kind).file;
    let mut data = Mapped::open_all(&file, budget.ram, "PNG")?;
    let read = read_of(&file, &mut data, kind, budget, cancel);
    if matches!(&read, Err(e) if e.kind == ErrorKind::Cancelled) {
        mapped::given_back(data.into());
    }
    read
}

/// `read`, of the file's bytes.
fn read_of(file: &Path, data: &mut Mapped, kind: Kind, budget: Budget, cancel: &AtomicI32) -> Result<Option<Picture>, Error> {
    let mut turns = true;
    if kind == Kind::Apng {
        let drop = match apng::reader(data) {
            apng::Reader::Imagecodecs { drop } => {
                turns = false;
                drop
            }
            apng::Reader::Pillow { drop, .. } => drop,
            apng::Reader::Libvips { .. } => None,
        };
        if let Some(drop) = drop {
            *data = Mapped::from_vec(apng::without(data, &drop)?);
        }
    }
    let data = &*data;
    let Some(more) = api::png_more(data).map_err(said)? else { return Ok(None) };
    let head = api::png_probe(data).map_err(said)?;
    let (w, h) = (head.width, head.height);
    // Rows that the file can't hold: no memory for them.
    if w as u128 * h as u128 * head.bit_depth as u128 / 8 > data.len() as u128 * api::PNG_MOST_INFLATION as u128 {
        return Ok(None);
    }
    let turn = if turns { exif_facts(chunks_before_idat(data).exif.as_deref()).0 } else { 1 };
    let mut picture = blank(kind, turn, (w, h), more.alpha, if more.sixteen { 16 } else { 8 }, 0, budget)?;
    let bytes = w as u64 * h as u64 * more.size() as u64;

    // This app's own file, if it stores the samples as they are to be.
    let own = (if more.sixteen { 16 } else { 8 }, if more.alpha { 6 } else { 2 });
    if let (1, Ok(Some(slabs))) = (turn, find_slabs(data, own)) {
        let workers = workers_for_in(bytes as usize, WORKER_BYTES, budget.workers);
        match from_slabs(data, &slabs, more, &mut picture, workers, cancel) {
            Err(e) if e.kind == ErrorKind::Damaged => {} // (Or another program wrote it anew: read as any other.)
            done => return picture.once(done).map(Some),
        }
    }
    let room = (budget.ram as f64 - bytes as f64) * WORK_SHARE;
    let threads = png_threads(bytes, png_decode_threads(room, budget.workers)) as i32;
    // (By name when all of the file is mapped, as the plain road.)
    let by_name = data.is_mapped().then_some(file);
    let all = match &mut picture.samples {
        Samples::U8(s) => PngInto::U8(s),
        Samples::U16(s) => PngInto::U16(s),
        Samples::F32(_) => return Err(Error::internal("a PNG of floats")),
    };
    let mut sound = false;
    let done = api::png_decode_rich(by_name, data, all, places(turn, w, h), w, h, more, threads, cancel).map(|s| sound = s).map_err(said);
    let picture = picture.once(done)?;
    Ok(sound.then_some(picture))
}

/// What dfv_core said: the file is damaged, but for its own troubles.
pub(super) fn said(e: CoreError) -> Error {
    match e.code {
        dfv_core::ERR_MEMORY => Error::memory(messages::NO_MEMORY_TO_READ),
        dfv_core::CANCELLED => Error::cancelled(),
        dfv_core::ERR_INTERNAL => Error::internal(e.message),
        _ => Error::damaged(e.message),
    }
}

/// Every slab, straight into its rows of the picture.
fn from_slabs(data: &[u8], file: &SlabInfo, more: PngMore, picture: &mut Picture, workers: usize, cancel: &AtomicI32) -> Result<(), Error> {
    let rows_per = file.rows_per.min(file.height);
    let each = rows_per as usize * file.width as usize * picture.channels();
    let mut parts: Vec<Mutex<PngInto>> = Vec::new();
    parts.try_reserve_exact(file.slabs.len()).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
    match &mut picture.samples {
        Samples::U8(s) => parts.extend(s.chunks_mut(each).map(|s| Mutex::new(PngInto::U8(s)))),
        Samples::U16(s) => parts.extend(s.chunks_mut(each).map(|s| Mutex::new(PngInto::U16(s)))),
        Samples::F32(_) => {}
    }
    run_tasks(parts.len(), workers, cancel, |i| {
        let rows = rows_per.min(file.height - i as u32 * rows_per);
        let part = std::mem::replace(&mut *parts[i].lock().unwrap_or_else(|p| p.into_inner()), PngInto::U8(&mut []));
        api::png_read_slab_rich(data, file.slabs[i], i == 0, rows, file.width, more, part, cancel).map_err(said)
    })
}
