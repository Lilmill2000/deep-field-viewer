//! An HEVC decoder of this program's own: heifer-hevc-dec, in Rust, one thread for
//! each picture, our copy with a fault put right (vendor/heifer-hevc-dec/Cargo.toml;
//! PHASE6_DESIGN 5.1, "Result of F9"). Only with the feature `bundled-hevc`.
//! It can't be stopped inside a picture: a cancel waits for the one at work.

use super::heif::{paired, Coded, Failed, Plane, Samples, Take};
use super::hevc;
use super::hevc_decoder::Format;
use heifer_hevc_dec::decoder::{decode_picture_view_into, CropWindow, DecodeOptions, DecodeWorkspace, DecodedFrameView};

pub struct Decoder {
    size: (u32, u32),
    format: Format,
    given: usize,
    space: Box<DecodeWorkspace>,
    /// A picture's data with its parameter sets; and its NV12.
    joined: Vec<u8>,
    nv12: Vec<u8>,
}

/// Pixels a window may cut off however small the picture.
const CUT_OFF: u64 = 16 << 20;

fn wrong(what: &str) -> Failed {
    Failed::NotPorted(format!("the HEVC decoder {what}"))
}

impl Decoder {
    pub fn new(size: (u32, u32), format: Format) -> Decoder {
        Decoder { size, format, given: 0, space: Default::default(), joined: Vec::new(), nv12: Vec::new() }
    }

    pub fn give(&mut self, head: &[u8], nals: &[&[u8]], take: &mut Take) -> Result<(), Failed> {
        const START: [u8; 4] = [0, 0, 0, 1];
        let k = self.given;
        self.given += 1;
        self.joined.clear();
        let long = head.len() + nals.iter().map(|n| n.len() + 4).sum::<usize>();
        self.joined.try_reserve(long).map_err(|_| Failed::Memory)?;
        self.joined.extend_from_slice(head);
        for n in nals {
            self.joined.extend_from_slice(&START);
            self.joined.extend_from_slice(n);
        }
        // As large as the stream says that it is coded, of which the file shows a
        // part (`Road::holds` is told so, too). One that shows next to nothing of what
        // it would have us unpack is damaged, or worse.
        let shown = u64::from(self.size.0.next_multiple_of(64)) * u64::from(self.size.1.next_multiple_of(64));
        let most = hevc::coded_pixels(head).filter(|&n| n <= 4 * shown + CUT_OFF).map_or(shown, |n| n.max(shown));
        let (view, _) = decode_picture_view_into(&self.joined, DecodeOptions::new().with_max_pixels(most), &mut self.space)
            .map_err(|e| Failed::NotPorted(e.to_string()))?;
        let c = view.crop();
        if (c.widths[0], c.heights[0]) != self.size {
            return Err(wrong("gave a picture of another size"));
        }
        // (Grey has no second depth.)
        let bits = view.bit_depth();
        if view.chroma_format() as u32 != u32::from(self.format.chroma) || bits.iter().take(if self.format.chroma == 0 { 1 } else { 2 }).any(|&b| b as u32 != u32::from(self.format.bits)) {
            return Err(wrong("gave a picture of another kind"));
        }
        match view {
            DecodedFrameView::U8(f, _) if self.format == Format::PLAIN => {
                let from = |p: usize, y: usize| &f.planes[p][(c.y[p] as usize + y) * f.widths[p] as usize + c.x[p] as usize..];
                let row = |p: usize, y: usize| &from(p, y)[..c.widths[p] as usize];
                take(k, paired((self.size.0 as usize, self.size.1 as usize), from(0, 0), f.widths[0] as usize, row, &mut self.nv12)?)
            }
            DecodedFrameView::U8(f, _) => {
                let plane = |p: usize| Plane { samples: Samples::U8(from(&f.planes[p], f.widths[p] as usize, &c, p)), stride: f.widths[p] as usize };
                take(k, Coded::Planes([0, 1, 2].map(plane)))
            }
            DecodedFrameView::U16(f, _) => {
                let plane = |p: usize| Plane { samples: Samples::U16(from(&f.planes[p], f.widths[p] as usize, &c, p)), stride: f.widths[p] as usize };
                take(k, Coded::Planes([0, 1, 2].map(plane)))
            }
        }
    }
}

/// Plane `p` from the first sample its window `c` shows.
fn from<'a, T>(plane: &'a [T], stride: usize, c: &CropWindow, p: usize) -> &'a [T] {
    plane.get(c.y[p] as usize * stride + c.x[p] as usize..).unwrap_or(&[])
}
