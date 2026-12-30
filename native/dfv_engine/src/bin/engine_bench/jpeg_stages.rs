//! `--jpeg-stages` (P6-R5n): what a JPEG and its shrinking cost on one thread, stage by
//! stage, with the very functions that the engine calls. For machines that nobody of us
//! has, as those with an Arm processor: there these lines say which stage is slow.

use std::sync::atomic::AtomicI32;
use std::time::Instant;

use dfv_core::api;
use dfv_engine::jpeg::{huffman, segments::segments};
use zune_jpeg::dfv::{CoeffLayout, CoeffRows};
use zune_jpeg::dfv_rows::{Rows, Steps};
use zune_jpeg::JpegDecoder;

/// Every coefficient of the picture, or (`all` false) one MCU row's again and again.
struct Coefficients {
    held: Vec<i16>,
    lens: Vec<usize>,
    all: bool,
}

impl CoeffRows for Coefficients {
    fn begin(&mut self, row: usize) -> [&mut [i16]; 4] {
        let per: usize = self.lens.iter().sum();
        let mut rest = &mut self.held[if self.all { row * per } else { 0 }..][..per];
        let mut parts: [&mut [i16]; 4] = Default::default();
        for (part, &n) in parts.iter_mut().zip(&self.lens) {
            let (one, more) = std::mem::take(&mut rest).split_at_mut(n);
            (*part, rest) = (one, more);
        }
        parts
    }
    fn end(&mut self, _row: usize) -> bool {
        true
    }
}

/// An MCU row's samples and the two rows of colour made as wide as the picture.
struct Planes {
    of: Vec<Vec<u8>>,
    wide: [Vec<u8>; 2],
}

impl Planes {
    fn transform(&mut self, l: &CoeffLayout, rows: &Rows, steps: &[Steps], mut held: &[i16]) {
        for (c, k) in l.components.iter().enumerate() {
            let (across, wide) = (k.h * l.mcu_x * 64, k.h * l.mcu_x * 8);
            for (r, blocks) in held[..k.v * across].chunks(across).enumerate() {
                rows.idct(blocks, &steps[c], &mut self.of[c][r * 8 * wide..], wide);
            }
            held = &held[k.v * across..];
        }
    }

    /// (The rows at the edges of an MCU row are made as if there were no other: the same work.)
    fn colour(&mut self, l: &CoeffLayout, rows: &Rows, out: &mut [u8]) {
        let (w, narrow, wide, v) = (l.width, l.mcu_x * 8, l.mcu_x * 8 * l.h_max, l.v_max);
        for (y, line) in out.chunks_mut(w * 3).enumerate() {
            let r = y / v;
            let far = if v == 1 { r } else if y % 2 == 0 { r.saturating_sub(1) } else { (r + 1).min(7) };
            if l.h_max == 2 {
                for (from, to) in self.of[1..].iter().zip(&mut self.wide) {
                    let (near, far) = (&from[r * narrow..][..narrow], &from[far * narrow..][..narrow]);
                    if v == 1 { rows.h2v1(near, to) } else { rows.h2v2(near, far, to) }
                }
                rows.rgb(&self.of[0][y * wide..], &self.wide[0], &self.wide[1], line);
            } else {
                rows.rgb(&self.of[0][y * wide..], &self.of[1][r * narrow..], &self.of[2][r * narrow..], line);
            }
        }
    }
}

/// The two quantisation tables of the file.
fn quantisers(data: &[u8]) -> Option<[u8; 128]> {
    let mut all = [1u8; 128];
    for s in segments(data).ok()?.iter().filter(|s| s.marker == 0xDB) {
        for table in data[s.start..s.end].chunks_exact(65) {
            all.get_mut((table[0] as usize) * 64..)?.get_mut(..64)?.copy_from_slice(&table[1..]);
        }
    }
    Some(all)
}

/// Rows to a strip: one MCU row of 4:2:0, as the export gives them (`export/through.rs`),
/// so that what each call costs by itself is in the times.
const STRIP: usize = 16;

/// The stages and their times in ms, `runs` each after `warmup` more.
pub fn stages(data: &[u8], warmup: usize, runs: usize) -> Result<Vec<(&'static str, Vec<f64>)>, String> {
    let mut found = Vec::new();
    let mut timed = |name, f: &mut dyn FnMut()| {
        let once = |_| {
            let t = Instant::now();
            f();
            t.elapsed().as_secs_f64() * 1000.0
        };
        found.push((name, (0..warmup + runs).map(once).skip(warmup).collect()));
    };
    let l = JpegDecoder::new(zune_core::bytestream::ZCursor::new(data)).dfv_coefficient_layout().ok().flatten().ok_or("no layout of a baseline JPEG")?;
    let shape: Vec<(usize, usize)> = l.components.iter().map(|k| (k.h, k.v)).collect();
    if !matches!(shape[..], [(1, 1) | (2, 1) | (2, 2), (1, 1), (1, 1)]) {
        return Err("only a baseline JPEG of three components, 4:4:4, 4:2:2 or 4:2:0".into());
    }
    let scan = huffman::parse_scan(data).ok_or("tables or a scan that aren't expected")?;
    let lens: Vec<usize> = (0..3).map(|c| l.row_len(c)).collect();
    let per: usize = lens.iter().sum();
    let mut one = Coefficients { held: vec![0; per], lens, all: false };
    let read = |to: &mut Coefficients| huffman::decode(data, &scan, &l, to).map(|_| ()).map_err(String::from);
    read(&mut one)?;
    timed("huffman_ms", &mut || drop(read(&mut one)));
    let mut all = Coefficients { held: vec![0; per * l.mcu_y], all: true, ..one };
    read(&mut all)?;

    let (rows, steps) = (Rows::new(), l.components.iter().map(|k| Steps::new(&k.qt)).collect::<Vec<_>>());
    let mut planes = Planes { of: l.components.iter().map(|k| vec![0; k.h * k.v * l.mcu_x * 64]).collect(), wide: [(); 2].map(|_| vec![0; l.mcu_x * 16]) };
    let (w, h) = (l.width, l.height);
    let mut px = vec![0u8; w * h * 3];
    timed("transform_ms", &mut || all.held.chunks(per).for_each(|row| planes.transform(&l, &rows, &steps, row)));
    let high = w * 3 * 8 * l.v_max;
    timed("upsampling_and_colour_ms", &mut || px.chunks_mut(high).for_each(|out| planes.colour(&l, &rows, out)));
    for (row, out) in all.held.chunks(per).zip(px.chunks_mut(high)) {
        planes.transform(&l, &rows, &steps, row);
        planes.colour(&l, &rows, out);
    }
    drop(all);

    // What an export does with these pixels: 4:2:0 with tables of its own, an MCU row at a time.
    let (q, go) = (quantisers(data).ok_or("no quantisation tables")?, AtomicI32::new(0));
    let wrong = |e: api::CoreError| format!("{e:?}");
    let strips = || px.chunks(STRIP * w * 3).map(|s| (s, (s.len() / w / 3) as u32));
    let (pitch, wide) = (w * 3, w as u32);
    let mut freq = Box::new([0u64; 1024]);
    let count = |freq: &mut [u64; 1024]| strips().try_for_each(|(s, n)| api::jpeg_count(&mut api::JpegPlanes::default(), s, pitch, wide, n, 3, 2, 2, &q, 0, freq, &go));
    count(&mut freq).map_err(wrong)?;
    let mut tables = [0u8; 4 * 272];
    for (t, table) in tables.chunks_mut(272).enumerate() {
        table.copy_from_slice(&api::jpeg_optimal_table(freq[t * 256..][..256].try_into().expect("256 of them"), 0, &go).map_err(wrong)?.0);
    }
    let codes = api::JpegCodes::new(&tables).map_err(wrong)?;
    timed("count_ms", &mut || drop(count(&mut freq)));
    let (mut out, mut mcus, mut kept) = (Vec::new(), api::JpegPlanes::default(), Vec::new());
    for (name, counts) in [("encode_ms", false), ("encode_and_count_ms", true)] {
        timed(name, &mut || for (s, n) in strips() {
            out.clear();
            drop(api::jpeg_strip_behind(&mut mcus, s, pitch, wide, n, 3, 2, 2, &q, &codes, &mut out, counts.then_some(&mut freq)));
        });
    }
    let mut whole = Vec::new();
    timed("count_and_keep_ms", &mut || {
        whole.clear();
        for (s, n) in strips() {
            drop(api::jpeg_count_keeping(&mut mcus, s, pitch, wide, n, 3, 2, 2, &q, 0, &mut freq, &mut kept, &|_| true, &go));
            whole.push(std::mem::take(&mut kept));
        }
    });
    timed("write_kept_ms", &mut || whole.iter().for_each(|kept| drop(api::jpeg_kept_strip(kept, &codes, 0, &mut out, &go))));

    for (name, dw, dh) in [("half_ms", w / 2, h / 2), ("third_ms", w / 3, h / 3), ("by_1.7_ms", w * 10 / 17, h * 10 / 17)] {
        let mut to = vec![0u8; dw * dh * 3];
        let mut make = || api::resize_rgb8(&px, pitch, wide, h as u32, [0.0, 0.0, w as f64, h as f64], &mut to, dw * 3, dw as u32, dh as u32, 0, 0, 1, &go);
        make().map_err(wrong)?;
        timed(name, &mut || drop(make()));
    }
    Ok(found)
}
