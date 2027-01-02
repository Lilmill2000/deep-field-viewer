//! A picture on the rich road, and what its resizer, its readers and the
//! writers need of it.

use std::alloc::{alloc_zeroed, Layout};

use crate::error::{Error, ErrorKind};
use crate::{messages, room};

/// The samples, `Picture::channels` of them a pixel, rows packed.
#[derive(Clone, Debug, PartialEq)]
pub enum Samples {
    U8(Vec<u8>),
    U16(Vec<u16>),
    /// 1.0 is white; brighter is allowed.
    F32(Vec<f32>),
}

impl Samples {
    pub fn len(&self) -> usize {
        match self {
            Samples::U8(v) => v.len(),
            Samples::U16(v) => v.len(),
            Samples::F32(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// As they lie in memory (the lowest byte first, on every system this runs
    /// on).
    pub(crate) fn bytes(&self) -> &[u8] {
        fn of<T>(v: &[T]) -> &[u8] {
            // SAFETY: the bytes of numbers that have no padding.
            unsafe { std::slice::from_raw_parts(v.as_ptr().cast(), std::mem::size_of_val(v)) }
        }
        match self {
            Samples::U8(v) => v,
            Samples::U16(v) => of(v),
            Samples::F32(v) => of(v),
        }
    }

    /// The same, to be written to.
    pub(crate) fn bytes_mut(&mut self) -> &mut [u8] {
        fn of<T>(v: &mut [T]) -> &mut [u8] {
            // SAFETY: the bytes of numbers that have no padding, and may be any.
            unsafe { std::slice::from_raw_parts_mut(v.as_mut_ptr().cast(), std::mem::size_of_val(v)) }
        }
        match self {
            Samples::U8(v) => v,
            Samples::U16(v) => of(v),
            Samples::F32(v) => of(v),
        }
    }
}

/// RGB or RGBA, upright. The colours are not multiplied by the transparency.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// The fourth sample of each pixel is its opacity.
    pub alpha: bool,
    pub samples: Samples,
}

impl Picture {
    /// A picture of zeros (black, or empty when `alpha`) to fill in: `bits` is
    /// 8, 16 or 32 (float). The Memory error when there isn't room for it.
    pub fn blank(width: u32, height: u32, alpha: bool, bits: u8) -> Result<Picture, Error> {
        let n = Some(3 + alpha as usize)
            .and_then(|n| n.checked_mul(width as usize)?.checked_mul(height as usize))
            .ok_or_else(no_memory)?;
        let samples = match bits {
            8 => Samples::U8(zeros(n)?),
            16 => Samples::U16(zeros(n)?),
            32 => Samples::F32(zeros(n)?),
            _ => return Err(Error::internal(format!("there are no samples of {bits} bits"))),
        };
        Ok(Picture { width, height, alpha, samples })
    }

    /// This picture if what was to be done to it is. After a cancel nobody waits for its
    /// memory to go.
    pub(crate) fn once(self, done: Result<(), Error>) -> Result<Picture, Error> {
        match done {
            Ok(()) => Ok(self),
            Err(e) => {
                if e.kind == ErrorKind::Cancelled {
                    self.give_back();
                }
                Err(e)
            }
        }
    }

    /// Its memory goes, which nobody waits for (`room::given_back`).
    pub(crate) fn give_back(self) {
        let bytes = self.samples.bytes().len();
        room::given_back(self, bytes);
    }

    /// Samples a pixel: 3 or 4.
    pub fn channels(&self) -> usize {
        3 + self.alpha as usize
    }

    /// Bits a sample: 8, 16 or 32 (float).
    pub fn bits(&self) -> u8 {
        match self.samples {
            Samples::U8(_) => 8,
            Samples::U16(_) => 16,
            Samples::F32(_) => 32,
        }
    }

    /// All of it, as the `area` (x, y, w, h) that the resizer and the PNG
    /// writer take.
    pub fn whole(&self) -> [u32; 4] {
        [0, 0, self.width, self.height]
    }

    /// `area` (x, y, w, h) lies inside the picture, has pixels, and the
    /// samples are all there; else an error in `what`'s name.
    pub fn check(&self, what: &str, area: [u32; 4]) -> Result<(), Error> {
        let [x, y, w, h] = area.map(|v| v as u64);
        let (sw, sh) = (self.width as u64, self.height as u64);
        if w == 0 || h == 0 || x + w > sw || y + h > sh {
            return Err(Error::value(format!("{what}: {w} x {h} pixels at {x}, {y} aren't inside a picture of {sw} x {sh}")));
        }
        let need = sw as u128 * sh as u128 * self.channels() as u128;
        if self.samples.len() as u128 != need {
            return Err(Error::value(format!("{what}: {} samples for a picture of {sw} x {sh}", self.samples.len())));
        }
        Ok(())
    }
}

/// The error for memory that isn't there: `plain_words` has the user's words.
pub(super) fn no_memory() -> Error {
    Error::memory(messages::NO_MEMORY_SAVE)
}

/// A number whose bytes may all be zero, and is 0 then.
///
/// # Safety
/// That has to be true of the type.
pub(crate) unsafe trait Zero: Copy {}
unsafe impl Zero for u8 {}
unsafe impl Zero for u16 {}
unsafe impl Zero for f32 {}

/// `n` zeros. The system zeroes the pages as they are first written to, on
/// whatever thread does that; memory it refuses is an error, not an abort.
pub(super) fn zeros<T: Zero>(n: usize) -> Result<Vec<T>, Error> {
    if n == 0 {
        return Ok(Vec::new());
    }
    let layout = Layout::array::<T>(n).map_err(|_| no_memory())?;
    // SAFETY: a size over 0 (`n` numbers of a type that has one); zeroed bytes
    // are `n` whole numbers (`Zero`), and a Vec<T> of that capacity has this
    // very layout.
    unsafe {
        let at = alloc_zeroed(layout) as *mut T;
        if at.is_null() {
            return Err(no_memory());
        }
        Ok(Vec::from_raw_parts(at, n, n))
    }
}
