//! JPEG 2000 in a strip or tile of a TIFF (P6-F6): the numbers of its
//! components as they are, whether it comes as a file or as a bare codestream.

use std::sync::atomic::AtomicI32;

use super::boxes::Said;
pub(crate) use super::look::Raw;
use super::look::Look;
use super::{coefficients, needs, no_memory, trouble, wave, NoRows, Reader};
use crate::error::Error;

/// The picture's width and height.
pub(crate) fn size(data: &[u8]) -> Option<(u32, u32)> {
    let said = Said::read(data)?;
    let look = Look::raw(&said.size, Raw { size: 1, signed: false, ycc: false });
    Some((look.width, look.height))
}

/// The bytes it takes to decode one of `samples` samples beside them (`coefficients`).
pub(crate) fn memory(samples: u128, deep: bool) -> u128 {
    samples * if deep { 4 } else { 2 } * 13 / 8 + (4 << 20)
}

/// The picture into `out`: `size`'s pixels, `channels` samples each. It may
/// take `most` bytes. None: it is damaged, or cut short.
pub(crate) fn samples(data: &[u8], out: &mut [u8], channels: usize, raw: Raw, most: u128, cancel: &AtomicI32, workers: usize) -> Result<Option<()>, Error> {
    let said = Said::read(data).ok_or_else(|| super::unreadable("there is no sound codestream in it"))?;
    let comps = &said.size.comps;
    if comps.len() != channels || comps.iter().any(|c| c.precision as usize > raw.size * 8) {
        return Err(Error::value(format!("it has {} components of up to {} bits", comps.len(), comps.iter().map(|c| c.precision).max().unwrap_or(0))));
    }
    let look = Look::raw(&said.size, raw);
    if out.len() as u128 != look.width as u128 * look.height as u128 * look.pixel() as u128 {
        return Err(Error::internal("the picture and the room for it differ in size"));
    }
    let stream = &data[said.boxes.stream.clone()];
    let tables = needs::tables(&said, stream, most)?;
    if tables + coefficients(&said, &look) > most || !crate::sys::room_for(0, wave::SPARE) {
        return Err(no_memory());
    }
    let reader = Reader::open(stream, comps.len(), most, workers, cancel).map_err(trouble)?;
    super::decode(reader, &said, look, super::Target::Frame(out), &crate::store::Opaque::default(), cancel, workers, &NoRows).map(|warning| warning.is_none().then_some(()))
}
