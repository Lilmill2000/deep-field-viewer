//! dav1d for one coded picture after the other: what a stream says of itself
//! ([`stream`]), a decoder ([`Decoder`]) and the frames it gives ([`Frame`]).

use std::borrow::Cow;
use std::ffi::{c_int, c_void};
use std::marker::PhantomData;
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use super::yuv::Sample;
use crate::clib::dav1d::*;

/// A stream's sequence header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stream {
    pub size: (usize, usize),
    pub format: Format,
    /// H.273's codes, 2 for what is not said.
    pub primaries: u16,
    pub transfer: u16,
    pub matrix: u16,
    pub full_range: bool,
    /// Grain may have to be laid on it.
    pub grain: bool,
    /// `SequenceHeader::chroma_position`.
    pub chroma_position: c_int,
}

/// How a picture's samples are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Format {
    /// `LAYOUT_*`.
    pub layout: c_int,
    /// 8, 10 or 12.
    pub bits: u8,
}

impl Format {
    /// Whether the chroma is halved across, and down (as shifts).
    pub fn halved(self) -> (usize, usize) {
        match self.layout {
            LAYOUT_I420 => (1, 1),
            LAYOUT_I422 => (1, 0),
            _ => (0, 0),
        }
    }

    /// Bytes of all planes of `w` x `h` pixels.
    pub fn bytes(self, w: usize, h: usize) -> u128 {
        let (x, y) = self.halved();
        let chroma = if self.layout == LAYOUT_I400 { 0 } else { 2 * (w.div_ceil(1 << x) as u128 * h.div_ceil(1 << y) as u128) };
        (w as u128 * h as u128 + chroma) * if self.bits > 8 { 2 } else { 1 }
    }
}

/// What the stream `data` says of its pictures, before any is decoded.
pub(crate) fn stream(data: &[u8]) -> Option<Stream> {
    // SAFETY: plain numbers, for which zero is a value; dav1d reads `data`
    // within its length and writes only `h`.
    let h = unsafe {
        let mut h: SequenceHeader = zeroed();
        if data.is_empty() || dav1d_parse_sequence_header(&mut h, data.as_ptr(), data.len()) != 0 {
            return None;
        }
        h
    };
    let code = |c: c_int| u16::try_from(c).unwrap_or(2);
    Some(Stream {
        size: (usize::try_from(h.max_width).ok()?, usize::try_from(h.max_height).ok()?),
        format: Format { layout: h.layout, bits: 8 + 2 * h.high_depth },
        primaries: code(h.primaries),
        transfer: code(h.transfer),
        matrix: code(h.matrix),
        full_range: h.full_range != 0,
        grain: h.grain(),
        chroma_position: h.chroma_position,
    })
}

/// Why a picture was not decoded.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Failed {
    Memory,
    Bad(String),
}

fn failed(status: c_int) -> Failed {
    match status {
        ENOMEM => Failed::Memory,
        s => Failed::Bad(format!("dav1d could not decode the picture (error {})", s.unsigned_abs())),
    }
}

/// An open decoder; it may keep reading the pictures' data (`'d`) until it is
/// dropped, which ends its threads.
pub(crate) struct Decoder<'d> {
    context: *mut Context,
    /// The layer to give; None: the best.
    layer: Option<u16>,
    used: bool,
    _data: PhantomData<&'d [u8]>,
}

impl<'d> Decoder<'d> {
    /// A decoder with `threads` threads of its own (1: this one alone), for
    /// frames of at most `size`, of the stream's operating point `point`; of
    /// a picture in layers, layer `layer`, or else the best.
    pub fn open(threads: usize, size: (usize, usize), point: u8, layer: Option<u16>) -> Result<Decoder<'d>, Failed> {
        let mut context = null_mut();
        // SAFETY: as dav1d.h says: the settings are filled in first.
        let status = unsafe {
            let mut s: Settings = zeroed();
            dav1d_default_settings(&mut s);
            s.n_threads = threads.clamp(1, 64) as c_int;
            s.max_frame_delay = 1;
            s.all_layers = layer.is_some().into();
            s.operating_point = c_int::from(point & 31);
            s.frame_size_limit = (size.0 as u64 * size.1 as u64).min(u32::MAX.into()) as u32;
            dav1d_open(&mut context, &s)
        };
        if status != 0 || context.is_null() {
            return Err(failed(status));
        }
        Ok(Decoder { context, layer, used: false, _data: PhantomData })
    }

    /// The first picture shown of the stream `data`, or its layer asked for.
    pub fn decode(&mut self, data: Cow<'d, [u8]>) -> Result<Frame, Failed> {
        if std::mem::replace(&mut self.used, true) {
            // What the last one held after its first picture is not this one's.
            // SAFETY: a live decoder.
            unsafe { dav1d_flush(self.context) }
        }
        self.first(data)
    }

    /// `decode`, given up if `cancel` says so meanwhile: what it returns then is worth
    /// nothing, and the decoder is to be dropped.
    pub fn decode_unless(&mut self, data: Cow<'d, [u8]>, cancel: &AtomicI32) -> Result<Frame, Failed> {
        struct There(*mut Context);
        // SAFETY: only for `dfv_dav1d_stop`, which is made for another thread.
        unsafe impl Send for There {}
        let (there, done) = (There(self.context), AtomicBool::new(false));
        std::thread::scope(|s| {
            let done = &done;
            let watch = move || {
                let there = there;
                while !done.load(Ordering::Acquire) {
                    if cancel.load(Ordering::Acquire) != 0 {
                        // SAFETY: the decoder is dropped after this thread has ended.
                        unsafe { dfv_dav1d_stop(there.0) }
                    }
                    std::thread::park_timeout(std::time::Duration::from_millis(20));
                }
            };
            // (Without another thread it can't be given up.)
            let watch = dfv_core::api::room_for_a_helper().and_then(|()| std::thread::Builder::new().spawn_scoped(s, watch)).ok();
            let got = self.decode(data);
            done.store(true, Ordering::Release);
            watch.inspect(|w| w.thread().unpark());
            got
        })
    }

    /// The same of `data` that goes on where the last did: a sequence's next picture.
    pub fn go_on(&mut self, data: Cow<'d, [u8]>) -> Result<Frame, Failed> {
        while std::mem::replace(&mut self.used, true) {
            // (A second picture in the same data is not shown.)
            // SAFETY: a live decoder; the picture is let go as it comes.
            unsafe {
                let mut p: Picture = zeroed();
                if dav1d_get_picture(self.context, &mut p) != 0 {
                    break;
                }
                dav1d_picture_unref(&mut p);
            }
        }
        self.first(data)
    }

    fn first(&mut self, data: Cow<'d, [u8]>) -> Result<Frame, Failed> {
        if data.is_empty() {
            return Err(Failed::Bad("a picture has no data".to_string()));
        }
        // SAFETY: the calls in the order dav1d.h gives. Borrowed data
        // outlives the decoder, so nothing is to be done when it lets go.
        unsafe {
            let mut input: Data = zeroed();
            match &data {
                Cow::Borrowed(d) => {
                    let status = dav1d_data_wrap(&mut input, d.as_ptr(), d.len(), Some(keep), null_mut());
                    if status != 0 {
                        return Err(failed(status));
                    }
                }
                Cow::Owned(d) => {
                    let room = dav1d_data_create(&mut input, d.len());
                    if room.is_null() {
                        return Err(Failed::Memory);
                    }
                    std::ptr::copy_nonoverlapping(d.as_ptr(), room, d.len());
                }
            }
            let mut p: Picture = zeroed();
            let status = loop {
                if input.sz > 0 {
                    let sent = dav1d_send_data(self.context, &mut input);
                    if sent != 0 && sent != EAGAIN {
                        break sent;
                    }
                }
                match dav1d_get_picture(self.context, &mut p) {
                    EAGAIN if input.sz > 0 => {}
                    0 if self.layer.is_some_and(|l| l != (*p.frame_hdr).spatial_id.into()) => dav1d_picture_unref(&mut p),
                    status => break status,
                }
            };
            dav1d_data_unref(&mut input);
            match status {
                0 => Ok(Frame(p, Default::default())),
                EAGAIN => Err(Failed::Bad(match self.layer {
                    Some(l) => format!("the file asks for layer {l} of its picture, which is not there"),
                    None => "the data holds no picture".to_string(),
                })),
                s => Err(failed(s)),
            }
        }
    }
}

unsafe extern "C" fn keep(_: *const u8, _: *mut c_void) {}

impl Drop for Decoder<'_> {
    fn drop(&mut self) {
        // SAFETY: opened by `open`, closed once.
        unsafe { dav1d_close(&mut self.context) }
    }
}

/// A decoded picture. It stays when its decoder is closed. One made larger
/// ([`Frame::scaled`]) has its planes in memory of its own.
pub(crate) struct Frame(Picture, [Vec<u16>; 3]);

// SAFETY: nobody writes a decoded frame, and the count of its holders is atomic.
unsafe impl Send for Frame {}
unsafe impl Sync for Frame {}

impl Frame {
    pub fn size(&self) -> (usize, usize) {
        (self.0.p.w as usize, self.0.p.h as usize)
    }

    pub fn format(&self) -> Format {
        Format { layout: self.0.p.layout, bits: self.0.p.bpc as u8 }
    }

    /// Row `y` of plane 0 (Y), 1 or 2 (U and V, which grey has not).
    pub fn row<T: Sample>(&self, plane: usize, y: usize) -> &[T] {
        let (mut w, mut h) = self.size();
        let format = self.format();
        if plane > 0 {
            let (x, y) = format.halved();
            (w, h) = (w.div_ceil(1 << x), h.div_ceil(1 << y));
        }
        assert!(y < h && !self.0.data[plane].is_null() && size_of::<T>() == if format.bits > 8 { 2 } else { 1 });
        // SAFETY: the plane has `h` rows of at least `w` samples, `stride`
        // bytes apart, and lives as long as `self`.
        unsafe {
            let row = (self.0.data[plane] as *const u8).offset(y as isize * self.0.stride[usize::from(plane > 0)]);
            std::slice::from_raw_parts(row as *const T, w)
        }
    }

    /// The picture made larger, to `size`, its samples blended.
    pub fn scaled(&self, size: (usize, usize)) -> Result<Frame, Failed> {
        let format = self.format();
        // SAFETY: plain numbers and pointers, for which zero is a value: a
        // picture that holds nothing of dav1d's.
        let mut to = Frame(unsafe { zeroed() }, Default::default());
        to.0.p = PictureParameters { w: size.0 as c_int, h: size.1 as c_int, ..self.0.p };
        for plane in 0..if format.layout == LAYOUT_I400 { 1 } else { 3 } {
            let (x, y) = if plane > 0 { format.halved() } else { (0, 0) };
            let (w, h) = (size.0.div_ceil(1 << x), size.1.div_ceil(1 << y));
            let (columns, rows) = (between(self.size().0, size.0, x)?, between(self.size().1, size.1, y)?);
            // In words, of two samples each where they are bytes.
            let stride = if format.bits > 8 { w } else { w.div_ceil(2) };
            let own = &mut to.1[plane];
            own.try_reserve_exact(stride * h).map_err(|_| Failed::Memory)?;
            own.resize(stride * h, 0);
            for (row, at) in own.chunks_exact_mut(stride).zip(rows) {
                // SAFETY: bytes are read from and written to words freely.
                match format.bits {
                    8 => self.blended(plane, at, &columns, unsafe { row.align_to_mut::<u8>().1 }),
                    _ => self.blended(plane, at, &columns, row),
                }
            }
            to.0.data[plane] = own.as_mut_ptr().cast();
            to.0.stride[usize::from(plane > 0)] = 2 * stride as isize;
        }
        Ok(to)
    }

    /// A row of a plane blended from two of this picture's, `at` as
    /// [`between`] gives it, and from the samples `columns` of them.
    fn blended<T: Sample>(&self, plane: usize, at: Between, columns: &[Between], out: &mut [T]) {
        let [above, below] = at.0.map(|y| self.row::<T>(plane, y));
        let mix = |a: u32, b: u32, share: u32| a * (256 - share) + b * share;
        for (o, &([a, b], share)) in out.iter_mut().zip(columns) {
            let [a, b] = [a, b].map(|x| mix(above[x].number().into(), below[x].number().into(), at.1));
            *o = T::of(((mix(a, b, share) + (1 << 15)) >> 16) as u16);
        }
    }
}

/// The two samples one of a larger picture lies between, and the second's
/// share of it in 256ths.
type Between = ([usize; 2], u32);

/// Where the samples of `to` pixels lie among those of `from`, which show the
/// same; `halved`: a sample for two pixels (1), midway between them, or for
/// each (0).
fn between(from: usize, to: usize, halved: usize) -> Result<Vec<Between>, Failed> {
    let last = from.div_ceil(1 << halved) - 1;
    let place = |i: usize| ((2 * i + 1) * from * 128 / to).saturating_sub(128).min(last * 256);
    let n = to.div_ceil(1 << halved);
    let all = (0..n).map(place).map(|at| ([at / 256, (at / 256 + 1).min(last)], (at % 256) as u32));
    crate::room::collected(n, all).map_err(|_| Failed::Memory)
}

impl Drop for Frame {
    fn drop(&mut self) {
        // SAFETY: a picture dav1d gave, let go once.
        unsafe { dav1d_picture_unref(&mut self.0) }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::fixture;
    use super::*;

    /// The one coded picture of a fixture.
    fn coded(name: &str) -> (Vec<u8>, Stream) {
        let file = fixture(name);
        let p = super::super::Picture::read(&file).unwrap();
        (super::super::joined(&file, &p.colour.data[0]).unwrap().into_owned(), p.colour.stream)
    }

    fn samples(f: &Frame) -> Vec<Vec<u16>> {
        let (halved, (w, h)) = (f.format().halved(), f.size());
        let planes = if f.format().layout == LAYOUT_I400 { 1 } else { 3 };
        let row = |plane, y| -> Vec<u16> {
            if f.format().bits > 8 {
                f.row::<u16>(plane, y).to_vec()
            } else {
                f.row::<u8>(plane, y).iter().map(|&v| v.into()).collect()
            }
        };
        let rows = |plane| if plane > 0 { h.div_ceil(1 << halved.1) } else { h };
        let all = (0..planes).map(|plane| (0..rows(plane)).flat_map(|y| row(plane, y)).collect::<Vec<_>>()).collect::<Vec<_>>();
        assert_eq!(all[0].len(), w * h);
        all
    }

    #[test]
    fn a_layer_by_its_number() {
        // Layer 0 has half the size, 1 and 2 the whole; `FrameHeader`'s
        // fields lie where dav1d has them.
        let (data, stream) = coded("avif_layers.avif");
        assert_eq!(stream.size, (90, 66));
        let best = Decoder::open(1, stream.size, 0, None).unwrap().decode(Cow::Borrowed(&data)).unwrap();
        for threads in [1, 4] {
            for (layer, size) in [(0, (45, 33)), (1, (90, 66)), (2, (90, 66))] {
                let mut d = Decoder::open(threads, stream.size, 0, Some(layer)).unwrap();
                for _ in 0..2 {
                    let f = d.decode(Cow::Borrowed(&data)).unwrap();
                    // SAFETY: dav1d's own picture has its header.
                    let head = unsafe { &*f.0.frame_hdr };
                    assert_eq!((head.width[1] as usize, head.height as usize), size);
                    assert_eq!((head.temporal_id, u16::from(head.spatial_id)), (0, layer));
                    assert_eq!(f.size(), size);
                    assert_eq!(samples(&f) == samples(&best), layer == 2);
                }
            }
        }
        for layer in [3, 256, 0xFFFE] {
            let e = Decoder::open(1, stream.size, 0, Some(layer)).unwrap().decode(Cow::Borrowed(&data)).err().unwrap();
            assert!(matches!(&e, Failed::Bad(why) if why.contains(&format!("layer {layer}"))), "{e:?}");
        }
    }

    #[test]
    fn a_stream_says_whether_it_has_grain() {
        // (`SequenceHeader::grain`: the field lies where dav1d has it.)
        let grain = |name| coded(name).1.grain;
        assert!(grain("avif_grain.avif") && grain("avif_grain_420.avif"));
        assert!(!["avif_420.avif", "avif_422.avif", "avif_grey.avif", "avif_10_444.avif", "avif_12_420.avif", "avif_pq.avif"].map(grain).contains(&true));
    }

    #[test]
    fn a_picture_can_be_given_up_inside() {
        for name in ["avif_420.avif", "avif_grid_10.avif", "avif_grain.avif"] {
            let (data, stream) = coded(name);
            for threads in [1, 2, 4] {
                for i in 0..20 {
                    let cancel = AtomicI32::new(i % 2);
                    let mut d = Decoder::open(threads, stream.size, 0, None).unwrap();
                    let got = std::thread::scope(|s| {
                        s.spawn(|| {
                            std::thread::sleep(std::time::Duration::from_micros(i as u64 * 50));
                            cancel.store(1, Ordering::Release);
                        });
                        d.decode_unless(Cow::Borrowed(&data), &cancel)
                    });
                    // All of it, or none; and it comes to an end.
                    if let Ok(f) = got {
                        assert_eq!(f.size(), stream.size);
                    }
                }
                let whole = Decoder::open(threads, stream.size, 0, None).unwrap().decode_unless(Cow::Borrowed(&data), &AtomicI32::new(0)).unwrap();
                let plain = Decoder::open(1, stream.size, 0, None).unwrap().decode(Cow::Borrowed(&data)).unwrap();
                assert!(samples(&whole) == samples(&plain), "{name}");
            }
        }
    }

    #[test]
    fn a_picture_made_larger_is_blended() {
        // Every layout and depth, against the same in floating point.
        for name in ["avif_420.avif", "avif_422.avif", "avif_grey.avif", "avif_10_420.avif", "avif_12_422.avif", "avif_10_444.avif"] {
            let (data, stream) = coded(name);
            let small = Decoder::open(2, stream.size, 0, None).unwrap().decode(Cow::Owned(data)).unwrap();
            let same = small.scaled(small.size()).unwrap();
            assert!(samples(&same) == samples(&small), "{name}, as large as it was");
            let from = small.size();
            for to in [(2 * from.0, 2 * from.1), (2 * from.0 - 1, 2 * from.1 - 1), (from.0 + 1, from.1), (351, 160)] {
                let large = small.scaled(to).unwrap();
                assert!(large.size() == to && large.format() == small.format());
                for (plane, (got, had)) in samples(&large).iter().zip(samples(&small)).enumerate() {
                    let (x2, y2) = if plane > 0 { small.format().halved() } else { (0, 0) };
                    let (w, from_w, from_h) = (to.0.div_ceil(1 << x2), from.0.div_ceil(1 << x2), from.1.div_ceil(1 << y2));
                    for (i, &v) in got.iter().enumerate() {
                        let at = |i: usize, from: usize, to: usize, n: usize| ((i as f64 + 0.5) * from as f64 / to as f64 - 0.5).clamp(0.0, (n - 1) as f64);
                        let (x, y) = (at(i % w, from.0, to.0, from_w), at(i / w, from.1, to.1, from_h));
                        let sample = |x: usize, y: usize| f64::from(had[y.min(from_h - 1) * from_w + x.min(from_w - 1)]);
                        let row = |y: usize| sample(x as usize, y) * (1.0 - x.fract()) + sample(x as usize + 1, y) * x.fract();
                        let want = row(y as usize) * (1.0 - y.fract()) + row(y as usize + 1) * y.fract();
                        // (Places are kept in 256ths of a sample.)
                        let near = f64::from(1u16 << (small.format().bits - 8)) * 2.0 + 0.5;
                        assert!((f64::from(v) - want).abs() <= near, "{name} to {to:?}, plane {plane}, sample {i}: {v}, not {want}");
                    }
                }
            }
        }
    }
}
