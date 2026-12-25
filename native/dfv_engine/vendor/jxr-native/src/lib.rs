//! Safe Rust JPEG XR parsing, CPU decoding, and Annex-A writing.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod accelerator;
mod analyze;
mod annex_a;
mod bit_reader;
mod bit_writer;
mod codestream;
mod coefficient;
mod cpu;
mod decode;
mod encode;
pub mod entropy;
mod error;
mod executor;
mod header;
mod memory;
mod metadata;
pub mod output_format;
mod pixel_format;
mod prepare;
pub mod reconstruct;
mod tail;
pub mod tile_decode;
mod tile_encode;

pub use accelerator::{
    AcceleratorCoefficients, PreparedAlphaCoefficients, prepare_accelerator_coefficients,
};
pub use annex_a::{AnnexAImage, AnnexAMetadata, AnnexAWriteOptions, parse_annex_a, write_annex_a};
pub use codestream::{ParsedCodestream, parse_codestream};
pub use coefficient::{coefficient_count, decode_coefficients, decode_coefficients_into};
pub use cpu::CpuCapabilities;
pub use decode::{
    CpuDecodeIntoOutput, CpuDecodeWorkspace, TakeRows, decode_cpu, decode_cpu_into_with_workspace, decode_cpu_rows,
    decode_cpu_u8_into_with_workspace, decode_cpu_with_workspace, prepare_output_format,
};
// DFV CHANGE: `encode_codestreams_while`.
pub use encode::{
    encode_annex_a, encode_codestream, encode_codestreams, encode_codestreams_while,
};
pub use error::NativeError;
pub use header::{
    CodestreamHeader, HeaderFlags, ImagePlaneHeader, ParsedHeaders, QuantizerSet,
    parse_codestream_headers,
};
// DFV CHANGE: `memory`.
pub use memory::NoMemory;
pub use metadata::image_info;
pub use pixel_format::{classify_annex_a_pixel_format, native_pixel_format};
pub use prepare::prepare_plan;
pub use tail::{CodestreamDirectory, ProfileLevel};
