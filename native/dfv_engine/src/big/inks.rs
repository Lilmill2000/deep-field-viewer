//! CMYK and YCCK JPEG (`super`) of one Huffman-coded scan: the coefficients of the
//! rows asked for, then what libjpeg makes of them, then their way to RGB.
//!
//! Progressive ones need all their coefficients at once, 8 bytes a pixel.

use std::sync::atomic::{AtomicI32, Ordering::Relaxed};
use std::sync::Arc;

use zune_core::colorspace::ColorSpace;
use zune_jpeg::dfv::{CoeffComponent, CoeffLayout};

use super::{damaged, said, At, Found, Rows, Source};
use crate::colour::cmyk::Inks;
use crate::error::Error;
use crate::jpeg::segments::read_header;
use crate::jpeg::two_stage::{Between, Inked};
use crate::jpeg::{huffman, rare};
use crate::mapped::Mapped;
use crate::messages;
use crate::rare::zeroed;
use crate::store::Order;
use crate::{BAND, RAM_SHARE};

struct Cmyk {
    data: Arc<Mapped>,
    width: usize,
    jpeg: Inked,
    inks: Inks,
}

pub(super) fn find(from: &Source) -> Option<Found> {
    let data = &from.data;
    let jpeg = read_header(data).ok()?;
    let frame = jpeg.frame.as_ref()?;
    if frame.bands != 4 || !matches!(frame.sof, 0xC0 | 0xC1) || frame.precision != 8 || frame.sampling.len() != 4 {
        return None;
    }
    let (width, height) = (frame.width as usize, frame.height as usize);
    // (The ordinary reader holds the four samples of every pixel besides the picture.)
    let much = width as f64 * height as f64 * 7.0 > from.ram as f64 * RAM_SHARE;
    (from.wants(width, height) || much).then_some(())?;
    let (inks, ycck) = rare::inks_of(data, &jpeg)?;
    let most = |side: fn(&(u8, u8)) -> u8| frame.sampling.iter().map(side).max().unwrap_or(0) as usize;
    let (h_max, v_max) = (most(|s| s.0), most(|s| s.1));
    if frame.sampling.iter().any(|&(h, v)| h == 0 || v == 0) {
        return None;
    }
    // (Of a block of 8 x 8 samples there are two codes, of a bit each, at least.)
    let blocks: usize = frame.sampling.iter().map(|&(h, v)| h as usize * v as usize).sum();
    from.holds(width, height, (8 * 64 * h_max * v_max).div_ceil(blocks))?;
    let components = frame.sampling.iter().enumerate().map(|(i, &(h, v))| {
        Some(CoeffComponent { h: h as usize, v: v as usize, qt: rare::quant(data, i)?.map(i32::from) })
    });
    let layout = CoeffLayout {
        width,
        height,
        h_max,
        v_max,
        mcu_x: width.div_ceil(8 * h_max),
        mcu_y: height.div_ceil(8 * v_max),
        components: components.collect::<Option<_>>()?,
        colorspace: if ycck { ColorSpace::YCCK } else { ColorSpace::CMYK },
    };
    let jpeg_rows = Inked::new(huffman::parse_scan(data)?, layout)?;
    let start = At::Inks(Box::new(jpeg_rows.start()));
    Some(Found {
        width,
        height,
        order: Order::Down,
        start,
        // (Two more rows of blocks are read for every piece.)
        unit: BAND as usize,
        bytes: 24,
        rows: Box::new(Cmyk { data: data.clone(), width, jpeg: jpeg_rows, inks }),
        bits: 8,
        grey: false,
        alpha: false,
        more: None,
        icc: jpeg.facts.icc.clone(),
        how: rare::VIPS.into(),
        turn: jpeg.facts.turn,
        ppi: jpeg.facts.ppi,
        moves: false,
        apart: None,
    })
}

impl Cmyk {
    fn between(at: &mut At) -> Result<&mut Between, Error> {
        if let At::Inks(at) = at { Ok(at) } else { Err(damaged()) }
    }
}

impl Rows for Cmyk {
    fn rows(&self, at: &mut At, y0: usize, y1: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
        let at = Cmyk::between(at)?;
        let from = at.at();
        let mut px = zeroed::<u8>(self.width * (y1 - y0) * 4).map_err(said)?;
        self.jpeg.rows(&self.data, at, y0, y1, &mut px, cancel)?;
        self.data.release(from, at.at().saturating_sub(from));
        self.inks.frame8(&px, true, out, 1, cancel)
    }

    fn pass(&self, at: &mut At, rows: usize, cancel: &AtomicI32) -> Result<(), Error> {
        self.jpeg.pass(&self.data, Cmyk::between(at)?, rows, cancel)
    }

    fn warning(&self) -> Option<String> {
        let cut = self.jpeg.cut.load(Relaxed).then(|| messages::DAMAGED_PART.to_string());
        cut.or_else(|| self.inks.said().map(messages::damaged_read))
    }
}
