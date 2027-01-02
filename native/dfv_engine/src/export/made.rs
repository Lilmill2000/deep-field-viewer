//! Pixels made for a writer: a crop resized, turned, or brought to sRGB
//! (steps 10 to 13 of `export`), from a picture in memory or one that is read
//! a few rows at a time.

use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::sync::atomic::AtomicI32;

use super::geometry::{
    affine_into, axis_crop_pixels, is_level, pixels, resize_into, resized_plan, smaller_plan, turn_area, turned_plan, AffineCall, CropBox,
    ResizeCall, View,
};
use super::parts::{Crop, Parts, Rows};
use super::progress::{Meter, Stage};
use super::{resample_refused, Refusal};
use crate::colour::ToSrgb;
use crate::error::{Error, ErrorKind};
use crate::sink::Frame;
use crate::work::{run_tasks, workers_for, COLOUR_ROWS};

/// `w` x `h` packed RGB pixels: in memory where they fit, else in a scratch file.
pub(super) enum Made {
    Ram(Vec<u8>),
    Disk(Frame),
}

impl Made {
    /// (Whole until the writer is done: see `Frame::kept`.)
    pub(super) fn kept(&self) -> Result<(), Refusal> {
        match self {
            Made::Ram(_) => Ok(()),
            Made::Disk(frame) => frame.kept().map_err(Refusal::Words),
        }
    }
}

impl Deref for Made {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Made::Ram(v) => v,
            // SAFETY: nothing else has the frame, so nothing writes it now.
            Made::Disk(frame) => unsafe { frame.rows_shared() },
        }
    }
}

impl DerefMut for Made {
    fn deref_mut(&mut self) -> &mut [u8] {
        match self {
            Made::Ram(v) => v,
            Made::Disk(frame) => {
                let len = frame.stride() * frame.height() as usize;
                // SAFETY: the frame's own writable bytes (`Frame::spill`), and
                // nothing else has it.
                unsafe { std::slice::from_raw_parts_mut(frame.as_ptr() as *mut u8, len) }
            }
        }
    }
}

/// The picture that pixels are made of.
#[derive(Clone, Copy)]
pub(super) enum Whole<'a> {
    Held(View<'a>),
    Rows(Rows<'a>),
}

impl Whole<'_> {
    pub(super) fn size(&self) -> (u32, u32) {
        match self {
            Whole::Held(v) => (v.w, v.h),
            Whole::Rows(r) => r.size,
        }
    }
}

/// How to make them.
pub(super) struct Maker<'a> {
    pub threads: usize,
    pub linear: bool,
    pub cancel: &'a AtomicI32,
    /// The bytes of memory there are for pixels and the writer together, and
    /// what the writer takes of them.
    pub room: f64,
    pub working: f64,
    /// The folder of the file to be written: a scratch file's, if need be.
    pub beside: &'a Path,
}

/// Why the rows of `Parts` stopped coming: the file's fault, or the memory's.
pub(super) fn reading_failed(e: Error) -> Refusal {
    match e.kind {
        ErrorKind::Cancelled => Refusal::Cancelled,
        ErrorKind::Memory => Refusal::Words(e),
        _ => Refusal::Load(e),
    }
}

impl Maker<'_> {
    /// Room for `w` x `h` pixels, in memory when there is `room` for them.
    fn pixels(&self, w: u32, h: u32, room: f64) -> Result<Made, Refusal> {
        if w as f64 * h as f64 * 3.0 <= room {
            if let Ok(v) = pixels(w, h) {
                return Ok(Made::Ram(v));
            }
        }
        crate::reduced::spill_frame(w, h, Some(self.beside)).map(Made::Disk).map_err(Refusal::Words)
    }

    /// Pixels for the writer.
    fn last(&self, w: u32, h: u32) -> Result<Made, Refusal> {
        self.pixels(w, h, self.room - self.working)
    }

    /// Pixels that are gone before the writer begins, beside those of the
    /// `w` x `h` it is given.
    fn between(&self, size: (u32, u32), (w, h): (u32, u32)) -> Result<Made, Refusal> {
        let last = w as f64 * h as f64 * 3.0;
        let held = if last <= self.room - self.working { last } else { 0.0 };
        self.pixels(size.0, size.1, self.room - held)
    }

    /// The level `crop` in a place of its own, brought to sRGB if asked.
    pub(super) fn copied(&self, from: &Whole, crop: Crop, to_srgb: Option<&ToSrgb>, stage: Stage) -> Result<Made, Refusal> {
        let mut out = self.last(crop.2, crop.3)?;
        self.copy(from, crop, to_srgb, &mut out, stage)?;
        Ok(out)
    }

    fn copy(&self, from: &Whole, crop: Crop, to_srgb: Option<&ToSrgb>, out: &mut [u8], stage: Stage) -> Result<(), Refusal> {
        let (x, y, w, h) = crop;
        let told = |s| stage.at(s);
        match from {
            Whole::Rows(rows) => {
                let parts = Parts::new(*rows, crop, to_srgb, self.cancel).map_err(reading_failed)?;
                parts.all_into(out, self.threads, &told).map_err(reading_failed)
            }
            Whole::Held(v) => {
                let (view, row) = (v.crop(x, y, w, h), w as usize * 3);
                let per = (1 << 18) / row + 1;
                let (to, meter) = (out.as_mut_ptr() as usize, Meter::new(&told, h as u64));
                let copy = |i: usize| {
                    let (a, b) = (i * per, ((i + 1) * per).min(h as usize));
                    // SAFETY: rows a..b of `out`, which only this task writes.
                    let part = unsafe { std::slice::from_raw_parts_mut((to as *mut u8).add(a * row), (b - a) * row) };
                    for (y, to) in (a..b).zip(part.chunks_exact_mut(row)) {
                        to.copy_from_slice(&view.data[y * view.stride..][..row]);
                    }
                    if let Some(to_srgb) = to_srgb {
                        to_srgb.convert(part)?;
                    }
                    meter.add((b - a) as u64);
                    Ok(())
                };
                let workers = workers_for(h as usize, COLOUR_ROWS).min(self.threads);
                run_tasks((h as usize).div_ceil(per), workers, self.cancel, copy).map_err(|e| match e.kind {
                    ErrorKind::Cancelled => Refusal::Cancelled,
                    _ => Refusal::Words(e),
                })
            }
        }
    }

    /// One resize of a plan, whose `region` lies in the picture.
    pub(super) fn resize(&self, from: &Whole, call: &ResizeCall, out: &mut [u8], stage: Stage) -> Result<(), Refusal> {
        let told = |s| stage.at(s);
        match from {
            Whole::Held(v) => resize_into(v, call, out, self.threads, self.cancel, &told).map_err(|e| resample_refused(e, self.cancel)),
            Whole::Rows(rows) => {
                let [x, y, w, h] = call.region;
                let parts = Parts::new(*rows, (x, y, w, h), None, self.cancel).map_err(reading_failed)?;
                parts
                    .resize_into(call, out, self.threads, &told)
                    .map_err(|e| parts.failure().map_or_else(|| resample_refused(e, self.cancel), reading_failed))
            }
        }
    }

    fn affine(&self, src: &[u8], call: &AffineCall, out: &mut [u8], stage: Stage) -> Result<(), Refusal> {
        let view = View { data: src, stride: call.src.0 as usize * 3, w: call.src.0, h: call.src.1 };
        affine_into(&view, call, out, self.threads, self.cancel, &|s| stage.at(s)).map_err(|e| resample_refused(e, self.cancel))
    }

    /// The box `b`, turned by `angle`, as `out_w` x `out_h` pixels, as
    /// `_native_resized` and `_native_turned` make them. `smaller`: `from` is held smaller than
    /// the picture is (`smaller_plan`).
    pub(super) fn resampled(
        &self,
        from: &Whole,
        b: CropBox,
        angle: f64,
        (out_w, out_h): (u32, u32),
        smaller: bool,
        stage: Stage,
    ) -> Result<Made, Refusal> {
        let (sw, sh) = from.size();
        // The first step, of whole rows and columns of the picture; the second;
        // and the part of the picture that they look at.
        let (resize, affine, area);
        if is_level(angle) {
            let ((x, y, w, h), plan) = if smaller {
                smaller_plan(b, (sw, sh), (out_w, out_h), self.linear)
            } else {
                let crop = axis_crop_pixels(b, sw, sh);
                (crop, resized_plan(crop.2, crop.3, out_w, out_h, self.linear))
            };
            resize = plan.resize.map(|call| {
                let [rx, ry, rw, rh] = call.region;
                ResizeCall { region: [x + rx, y + ry, rw, rh], ..call }
            });
            (affine, area) = (plan.affine, (x, y, w, h));
        } else {
            let plan = turned_plan(sw, sh, b, angle, out_w, out_h, self.linear).map_err(Refusal::Words)?;
            resize = plan.resize;
            (affine, area) = match (from, &resize) {
                (Whole::Rows(_), None) => {
                    // Only the part that is looked at is read: the matrix, which
                    // counts from the picture's corner, is told of its place.
                    let (x0, y0, x1, y1) = turn_area(sw, sh, b, angle, out_w as f64 / b[2]).map_err(Refusal::Words)?;
                    let mut call = plan.affine;
                    call.src = ((x1 - x0) as u32, (y1 - y0) as u32);
                    call.matrix[2] -= x0 as f64;
                    call.matrix[5] -= y0 as f64;
                    (Some(call), (x0 as u32, y0 as u32, call.src.0, call.src.1))
                }
                _ => (Some(plan.affine), (0, 0, sw, sh)),
            };
        }
        let mut out = self.last(out_w, out_h)?;
        let Some(affine) = affine else {
            // (`resized_plan` makes one call or both for a size that differs.)
            let call = resize.ok_or_else(|| Refusal::Words(Error::internal("nothing to resample")))?;
            self.resize(from, &call, &mut out, stage)?;
            return Ok(out);
        };
        // (To read or bring down a pixel, and to turn one, take about as long.)
        let read = if matches!(from, Whole::Rows(_)) { 4.0 } else { 0.5 };
        let first = read * area.2 as f64 * area.3 as f64;
        let part = stage.upto(first / (first + out_w as f64 * out_h as f64));
        match (from, &resize) {
            (_, Some(call)) => {
                let mut small = self.between((call.w, call.h), (out_w, out_h))?;
                self.resize(from, call, &mut small, part)?;
                self.affine(&small, &affine, &mut out, stage.upto(1.0))?;
                small.kept()?;
            }
            (Whole::Held(v), None) => {
                let view = v.crop(area.0, area.1, area.2, area.3);
                affine_into(&view, &affine, &mut out, self.threads, self.cancel, &|s| stage.at(s))
                    .map_err(|e| resample_refused(e, self.cancel))?;
            }
            (Whole::Rows(_), None) => {
                let mut near = self.between((area.2, area.3), (out_w, out_h))?;
                self.copy(from, area, None, &mut near, part)?;
                self.affine(&near, &affine, &mut out, stage.upto(1.0))?;
                near.kept()?;
            }
        }
        Ok(out)
    }

    /// `pixels` brought to sRGB where they are.
    pub(super) fn convert(&self, pixels: &mut [u8], w: u32, to_srgb: &ToSrgb, stage: Stage) -> Result<(), Refusal> {
        let told = |s| stage.at(s);
        let meter = Meter::new(&told, pixels.len() as u64);
        to_srgb.convert_frame_told(pixels, w as usize, self.cancel, &|n| meter.add(n as u64)).map_err(Refusal::Words)?;
        if super::cancelled(self.cancel) { Err(Refusal::Cancelled) } else { Ok(()) }
    }
}
