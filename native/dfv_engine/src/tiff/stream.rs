//! A strip decoded from its top, a part at a time (P6-F6): one as tall as the
//! picture is unpacked once, its rows go on as they come, and a cancel is seen
//! in between. What comes of each compression is what `Spec::codec_decode`
//! gives at once.

use libz_rs_sys as z;
use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError::SkipFrame};
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};
use std::io::Read;

use super::strips::{self, Codec, Inflater, LzmaStream};
use super::{lzw, Spec};
use crate::fax;

pub(super) enum Stream<'a> {
    Plain(&'a [u8]),
    Inflate(Inflate<'a>),
    PackBits(PackBits<'a>),
    Lzw(Box<lzw::Stream<'a>>),
    Zstd(Box<Zstd<'a>>),
    Lzma(LzmaStream<'a>),
    Fax(fax::Rows<'a>, usize),
}

impl<'a> Stream<'a> {
    /// Whether strips of this kind are read so. (`Spec::reverse`: their bits
    /// are turned round first, all of them.)
    pub(super) fn takes(spec: &Spec) -> bool {
        !spec.reverse && !matches!(spec.codec, Codec::Jpeg | Codec::Picture(_))
    }

    /// The bytes one holds for itself, at most.
    pub(super) fn memory(spec: &Spec) -> u64 {
        match spec.codec {
            Codec::Lzma => spec.lzma.each,
            Codec::Lzw => lzw::Stream::HOLDS,
            // (A window that is told in the frame, 8 MB from `zstd -19`, and a megabyte of rows.)
            Codec::Zstd => 10 << 20,
            _ => 64 << 10,
        }
    }

    /// The strip `data` of `rows` rows of `cols` pixels.
    pub(super) fn new(spec: &Spec, data: &'a [u8], rows: usize, cols: usize) -> Result<Stream<'a>, String> {
        Ok(match spec.codec {
            Codec::None => Stream::Plain(data),
            Codec::Deflate => Stream::Inflate(Inflate { inf: Inflater::new()?, data, used: 0, ended: false, libtiff: spec.libtiff }),
            Codec::PackBits => Stream::PackBits(PackBits { data, at: 0, left: 0, byte: None, libtiff: spec.libtiff }),
            Codec::Lzw => Stream::Lzw(Box::new(lzw::Stream::new(data).map_err(|e| e.to_string())?)),
            Codec::Zstd => Stream::Zstd(Box::new(Zstd { dec: FrameDecoder::new(), data, open: false, over: false })),
            Codec::Lzma => Stream::Lzma(LzmaStream::new(data, spec.lzma)?),
            Codec::Fax(of) => {
                let fax = of.strip(cols, rows)?;
                Stream::Fax(fax::Rows::new(data, fax).map_err(super::inside::said)?, fax.stride())
            }
            Codec::Jpeg | Codec::Picture(_) => return Err("a picture is decoded in one piece".into()),
        })
    }

    /// The next bytes, `out` full of them; fewer where the strip ends.
    pub(super) fn read(&mut self, out: &mut [u8]) -> Result<usize, String> {
        match self {
            Stream::Plain(data) => {
                let n = data.len().min(out.len());
                let (now, rest) = data.split_at(n);
                out[..n].copy_from_slice(now);
                *data = rest;
                Ok(n)
            }
            Stream::Inflate(s) => s.read(out),
            Stream::PackBits(s) => s.read(out),
            Stream::Lzw(s) => s.read(out).map_err(|e| e.to_string()),
            Stream::Zstd(s) => s.read(out),
            Stream::Lzma(s) => s.read(out),
            Stream::Fax(s, stride) => s.read(out).map(|rows| rows as usize * *stride).map_err(super::inside::said),
        }
    }

    /// After the last `read`: what the strip still says of what it holds is
    /// checked. The codec's warning, as `Spec::decode_warned` has it.
    pub(super) fn end(self) -> Result<Option<String>, String> {
        match self {
            Stream::Inflate(s) => s.end()?,
            Stream::Lzw(s) => s.end().map_err(|e| e.to_string())?,
            Stream::Zstd(s) => s.end()?,
            Stream::Lzma(s) => s.end()?,
            Stream::Fax(s, _) if s.damaged() > 0 => return Ok(Some(super::inside::FAX_DAMAGED.into())),
            Stream::PackBits(s) if s.libtiff && s.left > 0 => return Ok(Some(strips::discarding(s.left))),
            Stream::Fax(..) | Stream::PackBits(_) | Stream::Plain(_) => {}
        }
        Ok(None)
    }
}

/// A zlib stream, with the checks of `strips::inflate_until`, or libtiff's.
pub(super) struct Inflate<'a> {
    inf: Inflater,
    data: &'a [u8],
    used: usize,
    ended: bool,
    libtiff: bool,
}

impl Inflate<'_> {
    fn read(&mut self, out: &mut [u8]) -> Result<usize, String> {
        let mut made = 0;
        while made < out.len() && !self.ended {
            let before = (self.used, made);
            let r = self.inf.step(self.data, &mut self.used, out, &mut made);
            self.ended = r == z::Z_STREAM_END;
            if self.libtiff {
                strips::libtiff_inflated(&self.inf, r)?;
            } else {
                strips::inflated(r, (self.used, made) != before)?;
            }
        }
        Ok(made)
    }

    fn end(mut self) -> Result<(), String> {
        // (libtiff looks no further than its rows.)
        while !self.ended && !self.libtiff {
            let (before, mut one, mut spare) = (self.used, 0, [0u8; 1]);
            let r = self.inf.step(self.data, &mut self.used, &mut spare, &mut one);
            if one > 0 {
                break; // more rows than the picture has
            }
            self.ended = r == z::Z_STREAM_END;
            strips::inflated(r, self.used != before)?;
        }
        Ok(())
    }
}

/// PackBits, with the checks of `strips::packbits`, or libtiff's: there a run
/// that the data ends in is where it ends.
pub(super) struct PackBits<'a> {
    data: &'a [u8],
    at: usize,
    /// What is still to come of a run, and its byte when it is one over and over.
    left: usize,
    byte: Option<u8>,
    libtiff: bool,
}

impl PackBits<'_> {
    fn read(&mut self, out: &mut [u8]) -> Result<usize, String> {
        let cut = |made| if self.libtiff { Ok(made) } else { Err(strips::PACKBITS_CUT.to_string()) };
        let mut made = 0;
        while made < out.len() {
            if self.left == 0 {
                let Some(&n) = self.data.get(self.at) else { break };
                self.at += 1;
                match n as i8 {
                    -128 => continue,
                    n if n < 0 => {
                        let Some(&b) = self.data.get(self.at) else { return cut(made) };
                        self.at += 1;
                        (self.left, self.byte) = ((1 - n as isize) as usize, Some(b));
                    }
                    // (imagecodecs: a last byte of 0 ends the data quietly.)
                    0 if self.at == self.data.len() => break,
                    n if self.data.len() - self.at <= n as usize => return cut(made),
                    n => (self.left, self.byte) = (n as usize + 1, None),
                }
            }
            let n = self.left.min(out.len() - made);
            match self.byte {
                Some(b) => out[made..made + n].fill(b),
                None => {
                    out[made..made + n].copy_from_slice(&self.data[self.at..self.at + n]);
                    self.at += n;
                }
            }
            made += n;
            self.left -= n;
        }
        Ok(made)
    }
}

/// ZSTD frames, with the checks of `strips::zstd_until`.
pub(super) struct Zstd<'a> {
    dec: FrameDecoder,
    data: &'a [u8],
    /// A frame has begun, and there is more in it.
    open: bool,
    /// More has been decoded than was asked for.
    over: bool,
}

impl Zstd<'_> {
    fn read(&mut self, out: &mut [u8]) -> Result<usize, String> {
        self.some(out).map_err(strips::zstd_words)
    }

    fn some(&mut self, out: &mut [u8]) -> Result<usize, FrameDecoderError> {
        let mut made = 0;
        loop {
            if self.open {
                made += self.dec.read(&mut out[made..]).map_err(FrameDecoderError::FailedToDrainDecodebuffer)?;
                if made == out.len() {
                    self.over = self.dec.can_collect() != 0;
                    return Ok(made);
                }
                if self.dec.is_finished() {
                    self.open = false;
                    continue;
                }
                self.dec.decode_blocks(&mut self.data, BlockDecodingStrategy::UptoBytes(1 << 18))?;
            } else if self.data.is_empty() || made == out.len() {
                return Ok(made);
            } else {
                match self.dec.init(&mut self.data) {
                    Err(FrameDecoderError::ReadFrameHeaderError(SkipFrame { length, .. })) => {
                        self.data = self.data.get(length as usize..).ok_or(FrameDecoderError::FailedToSkipFrame)?;
                    }
                    begun => {
                        begun?;
                        self.open = true;
                    }
                }
            }
        }
    }

    fn end(mut self) -> Result<(), String> {
        // More rows than the picture has are not looked at, and then nothing
        // can be said of the sum of all of them.
        if self.over || self.read(&mut [0])? > 0 {
            return Ok(());
        }
        strips::zstd_sum(&self.dec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deflated(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; data.len() + 1000];
        let mut n = out.len() as z::uLongf;
        // SAFETY: both are as long as is said.
        let r = unsafe { z::compress2(out.as_mut_ptr(), &mut n, data.as_ptr(), data.len() as z::uLong, 6) };
        assert_eq!(r, z::Z_OK);
        out.truncate(n as usize);
        out
    }

    /// Good data, cut, changed and with more than the strip: a part at a time
    /// comes what comes at once.
    #[test]
    fn a_part_at_a_time_is_the_same() {
        let mut state = 3u32;
        let mut any = move |n: usize| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 8) as usize % n
        };
        let picture: Vec<u8> = (0..300_000usize).map(|i| if i / 997 % 3 == 0 { 9 } else { (i * i >> 7) as u8 }).collect();
        let bits: Vec<u8> = (0..150_000).map(|i| if i % 3 == 0 { any(256) as u8 } else { 200 }).collect();
        let (mut good, mut bad) = (0, 0);
        for (codec, data) in [(Codec::Deflate, deflated(&picture)), (Codec::PackBits, bits)] {
            for round in 0..300 {
                let mut data = data.clone();
                match round % 4 {
                    0 => data.truncate(1 + any(data.len())),
                    1 => (0..=any(3)).for_each(|_| {
                        let at = any(data.len());
                        data[at] = any(256) as u8;
                    }),
                    _ => {}
                }
                let len = if round % 3 == 0 { picture.len() } else { 1 + any(400_000) };
                let mut whole = vec![0u8; len];
                let n = strips::decode(codec, &data, &mut whole);
                let mut parts = vec![0u8; len];
                let got = (|| {
                    let mut s = match codec {
                        Codec::Deflate => Stream::Inflate(Inflate { inf: Inflater::new()?, data: &data, used: 0, ended: false, libtiff: false }),
                        _ => Stream::PackBits(PackBits { data: &data, at: 0, left: 0, byte: None, libtiff: false }),
                    };
                    let mut at = 0;
                    while at < len {
                        let some = (1 + any([50, 9000, 200_000][round % 3])).min(len - at);
                        let read = s.read(&mut parts[at..at + some])?;
                        at += read;
                        if read < some {
                            break;
                        }
                    }
                    s.end().map(|_| at)
                })();
                assert_eq!(got.is_ok(), n.is_ok(), "{codec:?} {round}: {got:?} for {n:?}");
                if n.is_ok() {
                    assert!(got == n && whole == parts, "{codec:?} {round}");
                }
                *(if n.is_ok() { &mut good } else { &mut bad }) += 1;
            }
        }
        assert!(good > 200 && bad > 50, "{good} good, {bad} bad");
    }
}
