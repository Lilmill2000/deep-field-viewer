//! Radiance HDR (Greg Ward's "Real Pixels", and the file format section of
//! Radiance's reference manual): three bytes of colour that share an exponent,
//! rows from 8 to 32,767 pixels in run lengths, others as they are.
//!
//! The file holds light, 1.0 for white: 8 and 16-bit pixels are written
//! through sRGB's curve, float ones are taken for light already. What is less
//! than nothing is black, as the format has no sign.

use super::pnm::{channel, light, start, write_pieces, Cut, Picture, Values};
use super::runs::Runs;
use super::{Out, Page};
use crate::export::Refusal;

const RUNS: Runs = Runs { least: 4, most: 127, most_other: 128, run: |n| (128 + n) as u8, other: |n| n as u8 };

pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let p = Picture::of(page, false)?;
    let (w, h) = (p.w, p.h);
    // (sRGB's red, green, blue and white. FORMAT is the last line: some readers stop there.)
    let head = format!("#?RADIANCE\nPRIMARIES=0.64 0.33 0.3 0.6 0.15 0.06 0.3127 0.329\nFORMAT=32-bit_rle_rgbe\n\n-Y {h} +X {w}\n");
    start(out, head.as_bytes())?;

    let table = |most: u32| Vec::from_iter((0..most + 1).map(|v| light(v as f64 / most as f64)));
    let row: Box<dyn Fn(u32, &mut [[u8; 4]]) + Sync> = match p.samples {
        Values::U8(v) => {
            // For each brightest value of a pixel all that the others may be.
            let t = table(255);
            let t = Vec::from_iter((0..256 * 256).map(|i| shared([t[i >> 8], t[(i & 255).min(i >> 8)], 0.0])));
            Box::new(move |y, dst| {
                for (d, s) in dst.iter_mut().zip(p.row(v, y).as_chunks::<3>().0) {
                    let of = &t[(s[0].max(s[1]).max(s[2]) as usize) << 8..][..256];
                    *d = [of[s[0] as usize][1], of[s[1] as usize][1], of[s[2] as usize][1], of[0][3]];
                }
            })
        }
        Values::U16(v) => {
            let t = table(65535);
            Box::new(move |y, dst| pixels(p.row(v, y), dst, |s| t[s as usize]))
        }
        Values::F32(v) => Box::new(move |y, dst| pixels(p.row(v, y), dst, |s| s)),
    };

    let in_runs = (8..32768).contains(&w);
    let cut = Cut::new(h, w * 4);
    let packed = if in_runs { 4 + 4 * RUNS.at_most(w) } else { 4 * w };
    write_pieces(page, out, cut.bands(), cut.rows() * packed, &|k, buf| {
        let band = cut.band(k);
        let done = band.end;
        buf.clear();
        let mut pixels = vec![[0; 4]; w];
        let mut plane = vec![0; w];
        for y in band {
            row(y, &mut pixels);
            if !in_runs {
                buf.extend_from_slice(pixels.as_flattened());
                continue;
            }
            buf.extend_from_slice(&[2, 2, (w >> 8) as u8, w as u8]);
            for c in 0..4 {
                channel(pixels.as_flattened(), 4, &mut plane, |s| [s[c]]);
                RUNS.pack(&plane, buf);
            }
        }
        done
    })
}

fn pixels<T: Copy>(src: &[T], dst: &mut [[u8; 4]], light: impl Fn(T) -> f32) {
    for (d, s) in dst.iter_mut().zip(src.as_chunks::<3>().0) {
        *d = shared(s.map(&light));
    }
}

/// Red, green and blue as whole numbers up to 255, and the exponent they
/// share: each stands for itself times 2 to the (exponent - 136).
fn shared(p: [f32; 3]) -> [u8; 4] {
    // (The largest number there is; and what isn't a number is black.)
    const MOST: f32 = 255.0 * (1u128 << 119) as f32;
    let p = p.map(|v| v.max(0.0).min(MOST));
    let most = p[0].max(p[1]).max(p[2]);
    // (So little that it has no exponent.)
    if most < 1e-36 {
        return [0; 4];
    }
    // The power of two just above it, and the step that makes it 128 to 255.
    let mut power = (most.to_bits() >> 23) as i32 - 126;
    let scale = |power: i32| f32::from_bits(((135 - power) as u32) << 23);
    if most * scale(power) >= 255.5 {
        power += 1;
    }
    let [r, g, b] = p.map(|v| (v * scale(power) + 0.5) as u8);
    [r, g, b, (power + 128) as u8]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shared_exponent() {
        // (By hand: 1.0 is 128 x 2 to the -7, and so on.)
        for (p, want) in [
            ([1.0, 0.5, 0.25], [128, 64, 32, 129]),
            ([0.0, 0.0, 0.0], [0, 0, 0, 0]),
            ([1e-38, 0.0, 0.0], [0, 0, 0, 0]),
            ([-3.0, 2.0, f32::NAN], [0, 128, 0, 130]),
            // 0.999 is 255.74 of 256: it is rounded to 256, which is 128 of the next power.
            ([0.999, 0.1, 0.0], [128, 13, 0, 129]),
            ([0.997, 0.1, 0.0], [255, 26, 0, 128]),
            ([1000.0, 1.0, 0.0], [250, 0, 0, 138]),
            ([f32::INFINITY, 0.0, 0.0], [255, 0, 0, 255]),
        ] {
            assert_eq!(shared(p), want, "{p:?}");
        }
        // The brightest is right to within one part in 256, the others to the same step.
        let mut v = 1e-30f32;
        while v < 1e30 {
            let [r, g, _, e] = shared([v, v / 3.0, 0.0]);
            let step = 2f64.powi(e as i32 - 136);
            assert!(r >= 128 && (r as f64 * step - v as f64).abs() <= step / 2.0, "{v}");
            assert!((g as f64 * step - v as f64 / 3.0).abs() <= step * 0.5001, "{v}");
            v *= 1.37;
        }
    }
}
