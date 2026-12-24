// DFV CHANGE (new file): a layer over the canvas, pixel on pixel, without the pipeline. The
// arithmetic is the high-precision pipeline's (`Gather`, `Scale1Float`, `SourceOverRgba`).

use super::solid::widest;
use crate::{PixmapMut, PixmapRef};

impl PixmapMut<'_> {
    /// DFV CHANGE: draws `layer`, whose first pixel lies at (`x`, `y`), over the canvas.
    pub fn draw_layer(&mut self, layer: PixmapRef, x: i32, y: i32, opacity: f32) {
        let (x, y) = (i64::from(x), i64::from(y));
        let x0 = x.max(0);
        let x1 = (x + i64::from(layer.width())).min(i64::from(self.width()));
        let row_bytes = layer.width() as usize * 4;
        let held = (layer.data().len() / row_bytes) as i64;
        let first = y + i64::from(layer.top());
        let y0 = first.max(i64::from(self.rows().top));
        let y1 = (first + held).min(i64::from(self.rows().bottom));
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let bytes = (x1 - x0) as usize * 4;
        for row in y0..y1 {
            let from = (row - first) as usize * row_bytes + (x0 - x) as usize * 4;
            let to = (row - i64::from(self.rows().top)) as usize * self.width() as usize * 4
                + x0 as usize * 4;
            let source = &layer.data()[from..from + bytes];
            let target = &mut self.data_mut()[to..to + bytes];
            if opacity == 1.0 {
                over(target, source);
            } else {
                over_part(target, source, opacity);
            }
        }
    }
}

widest! {
    fn over(target: &mut [u8], source: &[u8]) {
        // Mostly nothing or something whole, a stretch at a time.
        for (target, source) in target.chunks_mut(32).zip(source.chunks(32)) {
            if source.iter().all(|&s| s == 0) {
                continue;
            }
            for (d, s) in target.chunks_exact_mut(4).zip(source.chunks_exact(4)) {
                let keep = 255 - u32::from(s[3]);
                for i in 0..4 {
                    // (`d * keep / 255`, to the nearest)
                    let v = u32::from(d[i]) * keep + 128;
                    d[i] = (u32::from(s[i]) + ((v + (v >> 8)) >> 8)).min(255) as u8;
                }
            }
        }
    }
}

widest! {
    fn over_part(target: &mut [u8], source: &[u8], opacity: f32) {
        const FACTOR: f32 = 1.0 / 255.0;
        // Added to a small number it leaves that number, rounded, in the last bits.
        const ROUND: f32 = 12_582_912.0;

        for (target, source) in target.chunks_mut(32).zip(source.chunks(32)) {
            if source.iter().all(|&s| s == 0) {
                continue;
            }
            for (d, s) in target.chunks_exact_mut(4).zip(source.chunks_exact(4)) {
                let keep = 1.0 - f32::from(s[3]) * FACTOR * opacity;
                for i in 0..4 {
                    let v = f32::from(d[i]) * FACTOR * keep + f32::from(s[i]) * FACTOR * opacity;
                    d[i] = (v.max(0.0).min(1.0) * 255.0 + ROUND).to_bits() as u8;
                }
            }
        }
    }
}
