//! DFV CHANGE (Deep Field Viewer, P6-F20b, 25 Dec 2026; this file is DFV's own): the develop of a
//! frame that is too big for the memory, some rows at a time, with the pixels of the whole develop.
//!
//! The sensor's samples (2 bytes each) are held for the rows asked for and [`MARGIN`] beside them,
//! where the file gives rows by themselves; else all of them, once. All that a decode finds out
//! from the whole frame is the weight of the edge-aware demosaic's smoothing
//! (`edgeaware::Plan::set_noise_from`): the rows it looks at are read first.

use std::sync::{Arc, Mutex, OnceLock};

use flashraw_core::{BlackLevel, CancelToken, CorruptReason, Limits, PixelData, Profiler, RandomAccess, RawImage, Rect, Result};

use crate::{DecodeOptions, Demosaic, FlashRaw, RawFrame, decode_context, edgeaware, stagger};

/// Rows of samples needed above and below those developed: the demosaics reach `edgeaware::HALO`
/// at the most, the repair of a bad pixel a few more. Even, and more than a pattern's period.
const MARGIN: u32 = 24;

/// What a develop of some rows works on, in the place of samples it decodes itself.
#[derive(Debug, Default)]
pub(crate) struct Held {
    /// The samples from row `y` of the frame, in its whole width.
    pub image: Option<RawImage>,
    pub y: u32,
    /// The black level measured in the masked areas.
    pub black: Option<BlackLevel>,
    /// `edgeaware::Plan`'s weight; unknown at first: from the whole frame, or from `seen`.
    pub noise: OnceLock<f32>,
    /// The row of the frame to look at for that weight, and what was seen in all of them.
    pub look: Option<u32>,
    pub seen: Mutex<Vec<f32>>,
}

/// A frame to be developed some rows at a time.
pub struct Bands<'a> {
    raw: FlashRaw<'a>,
    opts: DecodeOptions,
    held: Arc<Held>,
    /// Rows that are decoded together; 0: the whole frame.
    unit: u32,
    /// Samples lost to damage, and whether the file ends too early.
    lost: u64,
    cut: bool,
    /// Samples are unpacked by one thread: a decoder that shares a stream out among several keeps
    /// what each made of it, four times the samples.
    sparing: bool,
    corrected: bool,
}

impl<'a> Bands<'a> {
    /// For `raw` developed with `opts`. None: this frame can only be developed whole (its samples
    /// don't lie in rows and columns, or a setting looks at all of it).
    pub fn new(raw: FlashRaw<'a>, opts: DecodeOptions) -> Result<Option<Self>> {
        let mut opts = opts.resolved()?;
        let info = raw.frame_info();
        opts.demosaic = opts.demosaic.resolve_for(info.cfa.as_ref(), opts.noise_reduction);
        let whole = stagger::of(raw.metadata(), info).is_some()
            || !opts.output.is_display()
            || opts.region.is_some()
            || opts.demosaic == Demosaic::HalfSize
            || opts.highlights == crate::Highlights::Reconstruct
            || opts.white_balance == crate::WhiteBalanceMode::Auto
            || opts.chromatic_aberration
            || opts.luma_noise_reduction > 0.0
            || opts.chroma_noise_reduction > 0.0
            || opts.output_profile.is_some()
            || opts.camera_profile.is_some();
        if whole {
            return Ok(None);
        }
        let corrections = raw.corrections(&opts)?;
        let lists = corrections.lists.as_ref();
        // (A frame-wide opcode, or a lens correction, reads all of the frame.)
        let by_rows = !corrections.run
            && !info.black_from_masked
            && lists.is_none_or(|l| !l.has_pixel_ops(0) && !l.has_pixel_ops(2) && l.streams_list2());
        let unit = match raw.decoder.random_access() {
            _ if !by_rows => 0,
            RandomAccess::Rows => 1,
            RandomAccess::Strips { rows } => rows,
            RandomAccess::Tiles { height, .. } => height,
            _ => 0,
        };
        let unit = if u64::from(unit) * 2 >= u64::from(info.height) { 0 } else { unit };
        Ok(Some(Bands { raw, opts, held: Arc::default(), unit, lost: 0, cut: false, sparing: false, corrected: corrections.run }))
    }

    /// The frame.
    pub fn raw(&self) -> &FlashRaw<'a> {
        &self.raw
    }

    /// Unpack the samples in the least memory, on one thread.
    pub fn sparing(mut self, sparing: bool) -> Self {
        self.sparing = sparing;
        self
    }

    /// What the samples take that wait for the rows below them; 0 once all are held.
    pub fn held_bytes(&self) -> usize {
        let i = self.held.image.as_ref().filter(|_| self.unit > 0);
        i.map_or(0, |i| i.height as usize * i.width as usize * i.cpp as usize * if matches!(i.data, PixelData::F32(_)) { 4 } else { 2 })
    }

    /// The rows decoded together, 0 for the whole frame: `rows` and [`Bands::margin`] beside them
    /// are held, brought to a multiple of these.
    pub fn unit(&self) -> u32 {
        self.unit
    }

    /// Rows held above and below those asked for.
    pub fn margin(&self) -> u32 {
        MARGIN
    }

    /// Whether the lens is corrected for.
    pub fn corrected(&self) -> bool {
        self.corrected
    }

    /// Samples lost to damage in what was read so far, and whether the file ends too early.
    pub fn damage(&self) -> (u64, bool) {
        (self.lost, self.cut)
    }

    /// Rows `y0..y1` of the picture (its crop, not turned), developed. Quickest from the top down.
    pub fn rows(&mut self, y0: u32, y1: u32, cancel: &CancelToken, threads: usize) -> Result<RawFrame> {
        self.opts.cancel = Some(cancel.clone());
        self.opts.threads = Some(threads.max(1));
        let info = self.raw.frame_info();
        let (width, height, crop) = (info.width, info.height, info.crop);
        if info.cfa.is_some() && self.unit > 0 && self.held.noise.get().is_none() {
            for y in edgeaware::noise_rows(height as usize) {
                let y = y as u32;
                self.hold(y.saturating_sub(MARGIN), (y + 1 + MARGIN).min(height))?;
                self.held().look = Some(y);
                self.develop(Rect::new(0, y, width, 1))?;
            }
            let held = self.held();
            held.look = None;
            let weight = edgeaware::noise_weight(std::mem::take(held.seen.get_mut().unwrap_or_else(|p| p.into_inner())));
            held.noise = OnceLock::from(weight);
        }
        let (a, b) = (crop.y + y0, crop.y + y1);
        self.hold(a.saturating_sub(MARGIN), (b + MARGIN).min(height))?;
        self.develop(Rect::new(crop.x, a, crop.width, b - a))
    }

    fn held(&mut self) -> &mut Held {
        // (No develop is at work: they all borrow `self`.)
        Arc::get_mut(&mut self.held).expect("the samples are nobody else's")
    }

    /// Hold the samples of rows `a..b` of the frame at least.
    fn hold(&mut self, a: u32, b: u32) -> Result<()> {
        let info = self.raw.frame_info();
        let (width, height) = (info.width, info.height);
        let have = self.held.image.as_ref().map_or(0..0, |i| self.held.y..self.held.y + i.height);
        if have.start <= a && b <= have.end {
            return Ok(());
        }
        let (a, end) = match self.unit {
            0 => (0, height),
            n => (a / n * n, b.div_ceil(n).saturating_mul(n).min(height)),
        };
        let old = self.held().image.take();
        // What is there already of it, at its top.
        let kept = old.filter(|_| have.start <= a && a < have.end).map(|i| i.crop(Rect::new(0, a - have.start, width, have.end - a)));
        let kept = kept.transpose()?;
        let from = kept.as_ref().map_or(a, |_| have.end);
        let (raw, opts) = (&self.raw, &self.opts);
        let profiler = Profiler::new();
        let decode = || -> Result<_> {
            flashraw_core::cancel::scope(opts.cancel.as_ref(), || {
                flashraw_core::cancel::check()?;
                let ctx = decode_context(opts, &profiler, flashraw_core::par::threads() > 1, true);
                let got = raw.decode_window(&ctx, Rect::new(0, from, width, end - from), &profiler)?;
                flashraw_core::cancel::check()?;
                Ok((got, ctx.take_warnings()))
            })
        };
        let ((image, black), warnings) = if opts.threads == Some(1) || self.sparing {
            flashraw_core::par::sequential(decode)?
        } else {
            match crate::thread_pool(opts.threads) {
                Some(p) => p.install(decode)?,
                None => decode()?,
            }
        };
        self.lost += warnings.iter().map(|w| w.samples_filled).sum::<u64>();
        self.cut |= warnings.iter().any(|w| matches!(w.reason, CorruptReason::Truncated(_)));
        let mut image = match kept {
            Some(kept) => below(kept, image, &opts.limits)?,
            None => image,
        };
        if self.unit == 0 {
            // (On the whole frame once, and not in each develop.)
            if let Some(l) = &mut raw.corrections(opts)?.lists {
                l.apply_list1(&mut image, raw.frame_info(), (0, 0), opts.threads != Some(1));
            }
        }
        let held = self.held();
        (held.image, held.y, held.black) = (Some(image), a, black);
        Ok(())
    }

    fn develop(&self, rows: Rect) -> Result<RawFrame> {
        let crop = self.held.look.is_none(); // (The rows looked at may lie outside.)
        self.raw.decode(DecodeOptions { region: Some(rows), crop, held: Some(self.held.clone()), ..self.opts.clone() })
    }
}

/// `b`'s rows below `a`'s.
fn below(a: RawImage, b: RawImage, limits: &Limits) -> Result<RawImage> {
    limits.check_dims(a.width, a.height + b.height, a.cpp)?;
    fn join<T: Copy>(a: Vec<T>, b: &[T]) -> Result<Vec<T>> {
        let mut out = Vec::new();
        out.try_reserve_exact(a.len() + b.len()).map_err(|_| crate::Error::OutOfMemory("rows of samples".into()))?;
        out.extend_from_slice(&a);
        out.extend_from_slice(b);
        Ok(out)
    }
    let data = match (a.data, &b.data) {
        (PixelData::U16(a), PixelData::U16(b)) => PixelData::U16(join(a, b)?),
        (PixelData::F32(a), PixelData::F32(b)) => PixelData::F32(join(a, b)?),
        _ => return Err(crate::Error::corrupt("rows of another kind of samples")),
    };
    Ok(RawImage { height: a.height + b.height, data, float_max: None, ..b })
}

/// The smoothing weight of `plan` for what `held` holds, a frame of `w` x `h`; or what is to be
/// seen for it in the row this develop is for (`Held::look`).
pub(crate) fn weigh(plan: &mut edgeaware::Plan, held: &Held, h: usize, gain: f32, fetch: &mut dyn FnMut(usize, &mut [f32]), w: usize) {
    if let Some(y) = held.look {
        let y = (y - held.y) as usize;
        plan.noise_of(y, &mut vec![0f32; w], gain, fetch, &mut held.seen.lock().unwrap_or_else(|p| p.into_inner()));
    } else if let Some(&weight) = held.noise.get() {
        plan.set_weight(weight);
    } else {
        plan.set_noise_from(w, h, gain, fetch);
        let _ = held.noise.set(plan.weight());
    }
}

const _: () = assert!(MARGIN as usize >= edgeaware::HALO + 8);
