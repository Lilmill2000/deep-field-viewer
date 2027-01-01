/*
 * Added by Deep Field Viewer (dfv_engine) to its vendored copy of zune-jpeg
 * 0.5.15; same licences as the rest of this crate (MIT, Apache-2.0 or Zlib).
 */

//! DFV CHANGE (new module): what dfv_engine's two-stage JPEG decoder
//! (`dfv_engine/src/jpeg/two_stage.rs`, design §5.1, SPEED_PLAN 1.3 step 3)
//! needs from zune-jpeg.
//!
//! - **Stage one** ([`JpegDecoder::dfv_decode_coefficients`]): zune's own
//!   Huffman decode of a baseline scan, on the calling thread, writing each
//!   MCU row's coefficients (as coded, natural order, `i16`) where the
//!   caller says, instead of doing the IDCT and colour conversion there.
//!   The MCU loop, the restart handling and the marker checks are those of
//!   `decode_mcu_ycbcr_baseline` / `inner_decode_mcu_width`
//!   (`mcu.rs`); every case that path would draw over (a Huffman error, data
//!   that runs out, an unexpected marker) is an error here, so that the
//!   caller can leave the file to `decode_into`, which draws it as before.
//! - **Stage two's pieces**: zune's IDCT and colour conversion as chosen for
//!   this crate (libjpeg's exact `islow` IDCT and `ycc_rgb_convert`, AVX2
//!   builds when the CPU has AVX2), as plain function pointers.

use alloc::vec::Vec;

use zune_core::bytestream::ZByteReaderTrait;
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;

/// What a buffer that the system has no memory for is refused with. (Its own way
/// was the end of the program.)
const NO_MEMORY: &str = "There is not enough memory for the picture";

/// `len` zeros, as `vec![0; len]` gives them, but refused with an error.
pub(crate) fn zeroes(len: usize) -> Result<Vec<i16>, DecodeErrors> {
    let refused = DecodeErrors::FormatStatic(NO_MEMORY);
    let Ok(layout) = core::alloc::Layout::array::<i16>(len) else { return Err(refused) };
    if len == 0 {
        return Ok(Vec::new());
    }
    // SAFETY: the size isn't 0; the block is the global allocator's with the
    // layout of a vector of `len` numbers, all of them 0, and the vector's own.
    unsafe {
        let p = alloc::alloc::alloc_zeroed(layout).cast::<i16>();
        if p.is_null() { Err(refused) } else { Ok(Vec::from_raw_parts(p, len, len)) }
    }
}

impl DecodeErrors {
    /// Whether it is for want of memory, not for what is in the file.
    pub fn is_no_memory(&self) -> bool {
        matches!(self, DecodeErrors::FormatStatic(NO_MEMORY))
    }
}

use crate::bitstream::BitStream;
use crate::decoder::{IDCTPtr, MAX_COMPONENTS};
use crate::errors::DecodeErrors;
use crate::idct::choose_idct_func;
use crate::marker::Marker;
use crate::misc::setup_component_params;
use crate::JpegDecoder;

/// DFV CHANGE (dfv_engine's CPU cap, PHASE4_DESIGN 5.2): set when the engine
/// is held below AVX2 (`DFV_SIM_CPU`, the small-PC profile). zune-jpeg
/// 0.5.15's only x86 vector paths are its AVX2 ones (IDCT, colour
/// conversion, upsampling: `idct.rs`, `color_convert.rs`, `upsampler.rs`);
/// it has no SSE4.1 builds, so below AVX2 the scalar code runs.
static DFV_NO_AVX2: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// DFV CHANGE: allow (true, the default) or forbid zune's AVX2 code for
/// decoders and function pointers chosen from now on.
pub fn dfv_set_avx2(allowed: bool) {
    DFV_NO_AVX2.store(!allowed, core::sync::atomic::Ordering::Relaxed);
}

/// DFV CHANGE: whether zune's AVX2 code may be chosen (the cap only; the
/// CPU itself is asked by `DecoderOptions::use_avx2`).
#[must_use]
pub fn dfv_avx2_allowed() -> bool {
    !DFV_NO_AVX2.load(core::sync::atomic::Ordering::Relaxed)
}

/// DFV CHANGE (P6-R5x): set when the engine is held to SSE2, for `dfv_rows`,
/// which has code for SSE4.1 as well.
static DFV_NO_SSE41: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// DFV CHANGE: allow (true, the default) or forbid `dfv_rows`' SSE4.1 code from now on.
pub fn dfv_set_sse41(allowed: bool) {
    DFV_NO_SSE41.store(!allowed, core::sync::atomic::Ordering::Relaxed);
}

/// DFV CHANGE: whether it may be chosen (the cap only).
#[must_use]
pub fn dfv_sse41_allowed() -> bool {
    !DFV_NO_SSE41.load(core::sync::atomic::Ordering::Relaxed)
}

/// DFV CHANGE: what every `options.use_avx2()` choice in this crate asks
/// instead: the CPU has AVX2 and the cap allows it.
pub(crate) fn dfv_use_avx2(options: &DecoderOptions) -> bool {
    options.use_avx2() && dfv_avx2_allowed()
}

/// One component of a frame, as stage one lays out its coefficients.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoeffComponent {
    /// Sampling factors (1 and 1 for a lone component: its scan is never
    /// interleaved).
    pub h: usize,
    pub v: usize,
    /// Its quantisation table, natural order.
    pub qt: [i32; 64],
}

/// A baseline frame whose one scan holds every component, as stage one
/// decodes it: `mcu_y` rows of `mcu_x` MCUs. In an MCU row, component `c`
/// has `v` rows of `h * mcu_x` blocks of 64 coefficients; block `(r, x)`
/// starts at `(r * h * mcu_x + x) * 64`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoeffLayout {
    pub width: usize,
    pub height: usize,
    pub h_max: usize,
    pub v_max: usize,
    pub mcu_x: usize,
    pub mcu_y: usize,
    /// In frame order.
    pub components: Vec<CoeffComponent>,
    /// YCbCr (three components) or Luma (one).
    pub colorspace: ColorSpace,
}

impl CoeffLayout {
    /// Coefficients of component `c` in one MCU row.
    #[must_use]
    pub fn row_len(&self, c: usize) -> usize {
        let k = &self.components[c];
        k.h * k.v * self.mcu_x * 64
    }
}

/// Where stage one writes each MCU row.
pub trait CoeffRows {
    /// The buffers for MCU row `row`, one per component in frame order, each
    /// [`CoeffLayout::row_len`] long. Rows come in order, once each.
    fn begin(&mut self, row: usize) -> [&mut [i16]; 4];
    /// Row `row` is written. False stops the decode (with an error).
    fn end(&mut self, row: usize) -> bool;
}

/// Why a decode stopped short of the end: its caller wanted no more of it
/// ([`CoeffRows::end`], or the `stop` of `dfv_decode_into_unless` and of
/// `dfv_progressive_coefficients_looking`).
pub const STOPPED: DecodeErrors = DecodeErrors::FormatStatic("stopped by the caller");

impl<T: ZByteReaderTrait> JpegDecoder<T> {
    /// DFV CHANGE (dfv_engine's JPEG-in-TIFF reader, `src/tiff/jpeg.rs`):
    /// take the frame's components as `colorspace` (YCbCr or RGB for three,
    /// Luma for one) whatever its markers and component ids say, as
    /// libjpeg does when the caller sets `jpeg_color_space` (tifffile does
    /// for TIFF pages). Call after `decode_headers`, before `decode_into`.
    pub fn dfv_set_input_colorspace(&mut self, colorspace: ColorSpace) {
        self.input_colorspace = colorspace;
    }

    /// The layout stage one would use, after reading the headers, or None
    /// for a frame it does not take: progressive, a first scan without
    /// every component, other than 1 or 3 components, 3 components that
    /// are not YCbCr, sampling factors over 2.
    ///
    /// # Errors
    /// The header errors of `decode_headers`, and a missing table.
    pub fn dfv_coefficient_layout(&mut self) -> Result<Option<CoeffLayout>, DecodeErrors> {
        self.decode_headers()?;
        if self.is_progressive || usize::from(self.num_scans) != self.components.len() {
            return Ok(None);
        }
        self.dfv_layout()
    }

    /// [`dfv_coefficient_layout`] for a progressive frame (P6-N3a), whatever
    /// components its first scan holds; None for one that isn't.
    ///
    /// [`dfv_coefficient_layout`]: JpegDecoder::dfv_coefficient_layout
    ///
    /// # Errors
    /// As there.
    pub fn dfv_progressive_layout(&mut self) -> Result<Option<CoeffLayout>, DecodeErrors> {
        self.decode_headers()?;
        if !self.is_progressive {
            return Ok(None);
        }
        self.dfv_layout()
    }

    fn dfv_layout(&mut self) -> Result<Option<CoeffLayout>, DecodeErrors> {
        let n = self.components.len();
        if usize::from(self.info.components) != n || !(n == 1 || n == 3) {
            return Ok(None);
        }
        // What `setup_component_params` turns 3 components with an Adobe
        // transform of 0 into (RGB) is not taken.
        let colorspace = match (n, self.input_colorspace) {
            (1, ColorSpace::Luma) => ColorSpace::Luma,
            (3, ColorSpace::YCbCr) => ColorSpace::YCbCr,
            _ => return Ok(None)
        };
        if self.components.iter().any(|c| !(1..=2).contains(&c.horizontal_sample) || !(1..=2).contains(&c.vertical_sample)) {
            return Ok(None);
        }
        let (width, height) = (usize::from(self.info.width), usize::from(self.info.height));
        if width == 0 || height == 0 {
            return Ok(None);
        }
        Ok(Some(if n == 1 {
            CoeffLayout {
                width,
                height,
                h_max: 1,
                v_max: 1,
                mcu_x: width.div_ceil(8),
                mcu_y: height.div_ceil(8),
                components: alloc::vec![CoeffComponent { h: 1, v: 1, qt: self.qt_for(0)? }],
                colorspace
            }
        } else {
            let (h_max, v_max) = (
                self.components.iter().map(|c| c.horizontal_sample).max().unwrap_or(1),
                self.components.iter().map(|c| c.vertical_sample).max().unwrap_or(1)
            );
            let mut components = Vec::with_capacity(3);
            for (i, c) in self.components.iter().enumerate() {
                components.push(CoeffComponent { h: c.horizontal_sample, v: c.vertical_sample, qt: self.qt_for(i)? });
            }
            CoeffLayout {
                width,
                height,
                h_max,
                v_max,
                mcu_x: width.div_ceil(8 * h_max),
                mcu_y: height.div_ceil(8 * v_max),
                components,
                colorspace
            }
        }))
    }

    /// Component `i`'s quantisation table, as `setup_component_params` takes it.
    fn qt_for(&self, i: usize) -> Result<[i32; 64], DecodeErrors> {
        let n = self.components[i].quantization_table_number as usize;
        self.qt_tables
            .get(n)
            .copied()
            .flatten()
            .ok_or(DecodeErrors::FormatStatic("No quantization table for a component"))
    }

    /// Stage one: Huffman-decode the scan of a frame [`dfv_coefficient_layout`]
    /// took (with that `layout`) into `rows`, an MCU row at a time.
    ///
    /// Ok means every MCU row was decoded as `decode_into` would have
    /// decoded it, with nothing it would draw over.
    ///
    /// [`dfv_coefficient_layout`]: JpegDecoder::dfv_coefficient_layout
    ///
    /// # Errors
    /// Anything that would make `decode_into` stop early or draw grey: a
    /// Huffman error, data that runs out before the last MCU row, a marker
    /// other than RST or a final EOI, and `rows.end` saying stop.
    pub fn dfv_decode_coefficients(
        &mut self, layout: &CoeffLayout, rows: &mut dyn CoeffRows
    ) -> Result<(), DecodeErrors> {
        setup_component_params(self)?;
        self.check_tables()?;
        let n = layout.components.len();
        if n != self.components.len() || usize::from(self.num_scans) != n {
            return Err(DecodeErrors::FormatStatic("layout does not fit the frame"));
        }
        let z_order = self.z_order;
        let z_scans = &z_order[..n];
        let mut stream = BitStream::new();
        let (mcu_x, mcu_y) = (layout.mcu_x, layout.mcu_y);

        for i in 0..mcu_y {
            // `decode_mcu_ycbcr_baseline` draws the rest grey from here.
            if stream.overread_by > 0 {
                return Err(DecodeErrors::FormatStatic("Premature end of buffer"));
            }
            let out = rows.begin(i);
            for (c, buf) in out.iter().enumerate().take(n) {
                if buf.len() != layout.row_len(c) {
                    return Err(DecodeErrors::FormatStatic("coefficient row of the wrong size"));
                }
            }
            for j in 0..mcu_x {
                for &k in z_scans {
                    let component = &mut self.components[k];
                    let dc_table = self.dc_huffman_tables[component.dc_huff_table % MAX_COMPONENTS]
                        .as_ref()
                        .ok_or(DecodeErrors::FormatStatic("DC table not found"))?;
                    let ac_table = self.ac_huffman_tables[component.ac_huff_table % MAX_COMPONENTS]
                        .as_ref()
                        .ok_or(DecodeErrors::FormatStatic("AC table not found"))?;
                    let (h, v) = (layout.components[k].h, layout.components[k].v);
                    let buf = &mut *out[k];
                    for v_samp in 0..v {
                        for h_samp in 0..h {
                            let at = ((v_samp * h * mcu_x) + j * h + h_samp) * 64;
                            let block: &mut [i16; 64] = (&mut buf[at..at + 64]).try_into().unwrap();
                            block.fill(0);
                            stream.decode_mcu_block_raw(
                                &mut self.stream,
                                dc_table,
                                ac_table,
                                block,
                                &mut component.dc_pred
                            )?;
                        }
                    }
                }

                self.todo = self.todo.wrapping_sub(1);

                if self.todo == 0 {
                    self.handle_rst_main(&mut stream)?;
                    continue;
                }

                if stream.marker.is_some() && stream.bits_left == 0 {
                    // `inner_decode_mcu_width` stops the row here; the MCUs
                    // after it would be drawn from stale data.
                    if j + 1 < mcu_x {
                        return Err(DecodeErrors::FormatStatic("scan data ends inside an MCU row"));
                    }
                    break;
                }
            }
            drop(out);
            if !rows.end(i) {
                return Err(STOPPED);
            }
            // `check_stream_marker_after_mcu_width`.
            if let Some(m) = stream.marker {
                match m {
                    Marker::EOI => {
                        if i + 1 < mcu_y {
                            return Err(DecodeErrors::FormatStatic("end of image before the last MCU row"));
                        }
                        stream.marker.take();
                        stream.seen_eoi = true;
                    }
                    Marker::RST(_) => {
                        if self.todo == 0 {
                            self.handle_rst(&mut stream)?;
                        }
                    }
                    _ => return Err(DecodeErrors::FormatStatic("marker inside the scan data"))
                }
            }
        }
        Ok(())
    }
}

/// The IDCT this crate's decoder uses (libjpeg's exact `islow`, AVX2 build
/// when the CPU has AVX2): a dequantised block, natural order, to 8 rows of
/// 8 samples `stride` apart, level-shifted and clamped to 0..=255.
#[must_use]
pub fn idct() -> IDCTPtr {
    choose_idct_func(&DecoderOptions::new_fast())
}
