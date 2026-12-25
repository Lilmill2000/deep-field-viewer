//! A picture whose rows are handed on as they are decoded, for one that is too big for
//! the memory (P6-F20b, `big::jxr`; PHASE6_DESIGN 5.3 rule 7).
//!
//! The library goes down a picture once and holds a few rows of it, whatever its tiles
//! are like (`jxr_native::decode_cpu_rows`, which is ours).

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;

use jxr_core::{ChannelLayout, DecodedSamples, PixelFormat};
use jxr_native::{decode_cpu_rows, CpuCapabilities, TakeRows};

use super::{black, failed, finish, planned, profile, resolution, told, Layout, Planned, Told, LIBRARY, NAME};
use crate::big::ROOM;
use crate::error::Error;
use crate::mapped::Mapped;
use crate::messages;
use crate::rare::{Got, Read};
use crate::small::Refused;
use crate::{messages::DAMAGED_PART, work::panic_error};

pub(crate) struct Down {
    data: Arc<Mapped>,
    told: Told,
    layout: Layout,
    planned: Planned,
    /// What the rows come as: the file's, or 8-bit RGB when it takes nothing to make.
    format: PixelFormat,
}

const RGB: PixelFormat = PixelFormat::U8(ChannelLayout::Rgb);

impl Down {
    /// The picture in `data`, if its size is one that is wanted.
    pub fn open(data: &Arc<Mapped>, wants: impl Fn(usize, usize) -> bool) -> Option<Down> {
        let told = told(data, ROOM).ok()?;
        let layout = told.layout.filter(|_| wants(told.width, told.height))?;
        let format = if layout.straight() { RGB } else { layout.format };
        let planned = planned(data, &told, &layout, format, 0).ok()?;
        Some(Down { data: data.clone(), told, layout, planned, format })
    }

    /// As it is stored.
    pub fn size(&self) -> (usize, usize) {
        (self.told.width, self.told.height)
    }

    pub fn how(&self) -> String {
        format!("{NAME} via {LIBRARY}")
    }

    /// The memory of a decode on `threads` threads, with `parts` of its rows and what
    /// is made of one.
    pub fn holds(&self, threads: usize, parts: usize) -> usize {
        let pixel = self.format.row_bytes(1).unwrap_or(1) * parts + self.layout.peak(false);
        // (16 rows or some times that come at once: `works_in`.)
        let rows = 16 * (2048 / self.told.width.div_ceil(16).max(1)).clamp(1, if threads == 1 { 16 } else { 8 });
        self.planned.works_alone_in(&self.told, threads) + rows * self.told.width * pixel
    }

    /// What the picture is like, by a row of it that is black, how it is to be turned,
    /// and its resolution.
    pub fn look(&self) -> Option<(Got, u8, Option<f64>)> {
        let n = self.layout.format.row_elements(self.told.width as u32)?;
        let mut got = self.finish(black(self.layout.format, n).ok()?, 1).ok()?;
        got.icc = profile(&self.data, &self.layout);
        Some((got, self.told.turn, resolution(&self.data)))
    }

    fn finish(&self, samples: DecodedSamples, rows: usize) -> Read {
        finish(&[], &self.layout, self.told.width, rows, samples, LIBRARY)
    }

    /// How many rows a part has.
    pub fn rows_of(&self, part: &DecodedSamples) -> usize {
        part.len() / self.format.row_elements(self.told.width as u32).unwrap_or(1).max(1)
    }

    /// A part as RGB, or as what RGB is made of.
    pub fn made(&self, part: DecodedSamples, rows: usize) -> Result<Vec<u8>, Read> {
        match part {
            DecodedSamples::U8(rgb) if self.format == RGB => Ok(rgb),
            part => Err(self.finish(part, rows)),
        }
    }

    /// The last row at or above `y` that a decode can begin at: its row of tiles' first.
    pub fn begin(&self, y: usize) -> usize {
        let (mut top, mut next) = (0, 0);
        for rows in &self.planned.parsed.headers.image.tile_heights_mb {
            next += *rows as usize * 16;
            if next > y.min(self.told.height - 1) {
                break;
            }
            top = next;
        }
        top
    }

    /// Decode the picture from row `top` on, on `threads` threads: `take` gets its rows,
    /// and stops it by `false`.
    pub fn decode(&self, top: usize, threads: usize, take: &mut TakeRows) -> Result<(), Error> {
        let memory = || Error::memory(messages::NO_MEMORY_TO_READ);
        if !crate::sys::room_for(0, (6 << 20) + self.planned.works_alone_in(&self.told, threads)) {
            return Err(memory());
        }
        let apart = match top {
            0 => None,
            _ => Some(planned(&self.data, &self.told, &self.layout, self.format, top).map_err(|_| Error::damaged(DAMAGED_PART))?),
        };
        let p = apart.as_ref().unwrap_or(&self.planned);
        let mut run = |cpu| decode_cpu_rows(&self.data, &p.parsed, &p.plan, &p.request, cpu, take);
        let cpu = CpuCapabilities::detect();
        // (Threads of its own: it waits for who takes its rows, and that is one of the
        // shared ones.)
        let pool = (threads > 1).then(|| rayon_core::ThreadPoolBuilder::new().num_threads(threads).build());
        let done = catch_unwind(AssertUnwindSafe(|| match pool {
            Some(Ok(pool)) => pool.install(|| run(cpu)),
            Some(Err(_)) | None => run(cpu.on_calling_thread()),
        }));
        match done.map_err(panic_error)?.map_err(failed) {
            Ok(()) => Ok(()),
            Err(Refused::Error(e)) => Err(e),
            Err(_) => Err(Error::damaged(DAMAGED_PART)),
        }
    }
}
