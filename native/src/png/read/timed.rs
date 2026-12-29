//! Where the time of opening a PNG goes on the machine this runs on
//! (P6-N3d): how many cores and workers there are, inflating alone by this
//! module's loop, by zlib-rs and by the system's own libraries, the sums and
//! the filters alone, and the whole on each road (`road_for`). It checks that
//! all of them make the same bytes, and prints; it judges nothing.
//!
//!     cargo test --release -p dfv_core --lib png_parts_timed -- --ignored --nocapture
//!
//! DFV_PNG names a file to use (8-bit RGB, not interlaced); without it two
//! pictures of 24 megapixels are made: one like a photo, and a page of marks
//! like text, which compresses 24 times. DFV_ROUNDS: how many turns (9);
//! each number is the median of them, with the least and the most.
use super::inflate::{Inflater, OutBuf, Seg, SegSource, OUT_SLACK, PAD, WSIZE};
use super::*;
use crate::png::zl;
use std::time::Instant;

/// The whole stream in memory, cut as `Store` cuts it, and the size of a segment.
pub struct Segs(Vec<Arc<Seg>>, usize);

const S: usize = 128 << 10;
const CHUNK: usize = 128 << 10;

impl SegSource for Segs {
    fn get(&self, idx: usize) -> Result<Arc<Seg>, Error> {
        self.0.get(idx).cloned().ok_or(Error::Truncated)
    }
    fn seg_size(&self) -> usize {
        self.1
    }
}

pub fn segs(z: &[u8], s: usize) -> Arc<Segs> {
    let count = z.len() / s + 1;
    Arc::new(Segs(
        (0..count)
            .map(|k| {
                let mut data = vec![0u8; s + PAD];
                let rest = &z[k * s..];
                let n = rest.len().min(s + PAD);
                data[..n].copy_from_slice(&rest[..n]);
                Arc::new(if k + 1 == count { Seg::last(data, rest.len()) } else { Seg::full(data, s, (rest.len() - s).min(s), k + 2 == count) })
            })
            .collect(),
        s,
    ))
}

/// A picture like a photo: soft shapes and a sensor's noise, Paeth on every
/// row (what the usual writers choose for one).
fn photo(w: usize, h: usize) -> Vec<u8> {
    let mut seed = 0x9E3779B97F4A7C15u64;
    let mut noise = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        // (the sum of four small ones: about a bell curve, 4.6 wide)
        (0..4).map(|k| (seed >> (8 + 9 * k)) as i32 & 7).sum::<i32>() - 14
    };
    let px: Vec<u8> = (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .flat_map(|(x, y)| {
            let (fx, fy) = (x as f32 / 611.0, y as f32 / 433.0);
            let v = 128.0 + 60.0 * (fx + fy * 0.4).sin() + 40.0 * (fy * 1.7 - fx * 0.6).cos();
            [1.0f32, 0.92, 0.8].map(|c| ((v * c) as i32 + noise()).clamp(0, 255) as u8)
        })
        .collect();
    png_of(w, h, 4, &px)
}

/// A page: lines of words made of 26 marks, coloured boxes with a fine grain among them.
fn page(w: usize, h: usize) -> Vec<u8> {
    let mix = |v: usize| ((v as u64 + 1).wrapping_mul(0x9E3779B97F4A7C15) >> 29) as usize;
    let px: Vec<u8> = (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .flat_map(|(x, y)| {
            let (cx, cy) = (x / 12, y / 20);
            let place = mix(cy * 7919 + cx);
            // (5 x 7 dots of 2 x 2 pixels, no mark between two words)
            let (dx, dy) = (x % 12 / 2, y % 20 / 2);
            let ink = place % 6 != 0 && dx < 5 && dy < 7 && mix(place % 26 * 64 + dy * 5 + dx) & 1 == 1;
            let block = mix((y / 256) * 311 + x / 400);
            let paper = if block % 5 == 0 { [4, 9, 14].map(|c| (0x80 | (block >> c) as u8 >> 1) + (mix(mix(y * w + x)) >> c & 1) as u8) } else { [255; 3] };
            if ink { [20, 20, 30] } else { paper }
        })
        .collect();
    png_of(w, h, 2, &px)
}

/// The file of these RGB pixels: one filter on every row, deflate level 6.
fn png_of(w: usize, h: usize, filter: u8, px: &[u8]) -> Vec<u8> {
    let rb = w * 3;
    let mut raw = Vec::with_capacity((rb + 1) * h);
    for y in 0..h {
        raw.push(filter);
        for i in 0..rb {
            let at = |dy: usize, dx: usize| if y < dy || i < dx { 0 } else { px[(y - dy) * rb + i - dx] };
            let near = if filter == 2 { at(1, 0) } else { unfilter::paeth(at(0, 3), at(1, 0), at(1, 3)) };
            raw.push(px[y * rb + i].wrapping_sub(near));
        }
    }
    let mut z = vec![0x78, 0x9C];
    zl::Deflater::new(6, 0, 8).run(&raw, true, &mut z, None);
    z.extend_from_slice(&zl::adler32(&raw).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |name: &[u8; 4], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(data);
        out.extend_from_slice(&zl::crc32(zl::crc32(0, name), data).to_be_bytes());
    };
    let size = [(w as u32).to_be_bytes(), (h as u32).to_be_bytes()].concat();
    chunk(b"IHDR", &[&size[..], &[8, 2, 0, 0, 0]].concat());
    z.chunks(64 << 10).for_each(|part| chunk(b"IDAT", part));
    chunk(b"IEND", &[]);
    out
}

fn stream_of(file: &[u8]) -> Vec<u8> {
    let (mut at, mut z) = (8, Vec::new());
    while at + 12 <= file.len() {
        let n = u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        if &file[at + 4..at + 8] == b"IDAT" {
            z.extend_from_slice(&file[at + 8..at + 8 + n]);
        }
        at += 12 + n;
    }
    z
}

/// This module's loop, a chunk at a time as `SerialSource` runs it.
fn own(src: &Arc<Segs>, mut each: impl FnMut(&[u8])) {
    let mut inf = Inflater::new(src.clone(), 16).unwrap();
    let mut o = OutBuf { buf: vec![0u8; WSIZE + CHUNK + OUT_SLACK], pos: WSIZE, valid_start: WSIZE, marker_bound: 0 };
    loop {
        if o.pos > WSIZE {
            let keep = WSIZE.min(o.pos - o.valid_start);
            o.buf.copy_within(o.pos - keep..o.pos, WSIZE - keep);
            (o.valid_start, o.pos) = (WSIZE - keep, WSIZE);
        }
        let stop = inf.run(&mut o, u64::MAX, WSIZE + CHUNK).unwrap();
        each(&o.buf[WSIZE..o.pos]);
        if stop == inflate::Stop::Done {
            return;
        }
    }
}

fn zlib_rs(z: &[u8], mut each: impl FnMut(&[u8])) {
    let mut out = vec![0u8; CHUNK];
    let mut inf = zl::Inflating::new(&z[2..z.len() - 4]).unwrap();
    while !inf.is_over() {
        let n = inf.some(&mut out).expect("a sound stream");
        each(&out[..n]);
    }
}

/// Raw deflate (no header, no sum) through the system's zlib.
#[cfg(unix)]
fn system_zlib(mut deflated: &[u8], mut each: impl FnMut(&[u8])) {
    let mut z = system::Zlib::new().unwrap();
    let mut out = vec![0u8; CHUNK];
    loop {
        let (used, made, over) = z.step(deflated, &mut out).expect("a sound stream");
        each(&out[..made]);
        deflated = &deflated[used..];
        if over {
            return;
        }
    }
}

/// The same through Apple's Compression framework (COMPRESSION_ZLIB); None where there is none.
#[cfg(unix)]
fn compression(deflated: &[u8], mut each: impl FnMut(&[u8])) -> Option<()> {
    use std::ffi::c_int;
    #[repr(C)]
    struct Stream {
        dst: *mut u8,
        dst_size: usize,
        src: *const u8,
        src_size: usize,
        state: *mut c_void,
    }
    type Init = unsafe extern "C" fn(*mut Stream, c_int, c_int) -> c_int;
    type Process = unsafe extern "C" fn(*mut Stream, c_int) -> c_int;
    type Destroy = unsafe extern "C" fn(*mut Stream) -> c_int;
    let lib = c"/usr/lib/libcompression.dylib";
    // SAFETY: compression.h's types; to decode is 1, zlib 0x205, to finalize 1; both runs are live.
    unsafe {
        let init: Init = system::find(lib, c"compression_stream_init")?;
        let process: Process = system::find(lib, c"compression_stream_process")?;
        let destroy: Destroy = system::find(lib, c"compression_stream_destroy")?;
        let mut s: Box<Stream> = Box::new(std::mem::zeroed());
        assert_eq!(init(&mut *s, 1, 0x205), 0);
        let mut out = vec![0u8; CHUNK];
        (s.src, s.src_size) = (deflated.as_ptr(), deflated.len());
        loop {
            (s.dst, s.dst_size) = (out.as_mut_ptr(), CHUNK);
            let r = process(&mut *s, 1);
            assert!(r == 0 || r == 1, "the Compression framework says {r}");
            each(&out[..CHUNK - s.dst_size]);
            if r == 1 {
                break;
            }
        }
        destroy(&mut *s);
    }
    Some(())
}

/// What macOS says of its processor; None for a name it doesn't know.
#[cfg(target_os = "macos")]
fn about(name: &CStr) -> Option<String> {
    extern "C" {
        fn sysctlbyname(name: *const c_char, old: *mut c_void, len: *mut usize, new: *mut c_void, new_len: usize) -> i32;
    }
    let (mut buf, mut len) = ([0u8; 256], 256usize);
    // SAFETY: room for 256 bytes, and it says how many it wrote.
    if unsafe { sysctlbyname(name.as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) } != 0 {
        return None;
    }
    Some(match len {
        4 => u32::from_ne_bytes(buf[..4].try_into().unwrap()).to_string(),
        8 => u64::from_ne_bytes(buf[..8].try_into().unwrap()).to_string(),
        _ => String::from_utf8_lossy(&buf[..len]).trim_end_matches('\0').to_string(),
    })
}

struct Row {
    name: String,
    ms: Vec<f64>,
}

#[test]
#[ignore = "a timing: see the head of this file"]
fn png_parts_timed() {
    let rounds = std::env::var("DFV_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(9usize);
    println!("PNG machine: {} {}, usable CPUs {}, pool {}", std::env::consts::OS, std::env::consts::ARCH, crate::pool::usable_cpus(), pool().current_num_threads());
    #[cfg(target_os = "macos")]
    for name in [c"machdep.cpu.brand_string", c"hw.ncpu", c"hw.nperflevels", c"hw.perflevel0.physicalcpu", c"hw.perflevel1.physicalcpu",
                 c"hw.cachelinesize", c"hw.pagesize", c"hw.perflevel0.l1dcachesize", c"hw.perflevel0.l2cachesize", c"kern.hv_vmm_present"] {
        println!("PNG machine: {} = {}", name.to_str().unwrap(), about(name).unwrap_or("not known".into()));
    }
    #[cfg(unix)]
    println!("PNG machine: the system's zlib is {}", system::version().unwrap_or("not there".into()));
    match std::env::var_os("DFV_PNG") {
        Some(p) => parts_of("the file", &std::fs::read(p).unwrap(), rounds),
        None => {
            parts_of("photo", &photo(6000, 4000), rounds);
            parts_of("page", &page(6000, 4000), rounds);
        }
    }
}

/// Every part of opening `file`, printed under `title`.
fn parts_of(title: &str, file: &[u8], rounds: usize) {
    let src = Source::Mem(file.as_ptr(), file.len());
    // SAFETY: `file` outlives every use of `src`.
    let h = container::read_header(&mut unsafe { src.open() }.unwrap_or_else(|_| panic!("not a PNG")).0).unwrap();
    assert_eq!((h.color_type, h.bit_depth, h.interlace), (2, 8, 0), "an 8-bit RGB file, not interlaced");
    let (w, hgt) = (h.width as usize, h.height as usize);
    let rb = w * 3;
    let z = stream_of(file);
    let cut = segs(&z, S);
    let mut raw = Vec::with_capacity((rb + 1) * hgt);
    own(&cut, |part| raw.extend_from_slice(part));
    assert_eq!(raw.len(), (rb + 1) * hgt);

    println!("PNG {title}: {w} x {hgt}, {:.1} MB, {:.1} MB inflated ({:.1} times); {rounds} rounds",
             file.len() as f64 / 1e6, raw.len() as f64 / 1e6, raw.len() as f64 / file.len() as f64);

    // Any library must make these bytes; asked once, before the clock runs.
    let same = |name: &str, run: &mut dyn FnMut(&mut dyn FnMut(&[u8]))| {
        let mut at = 0;
        run(&mut |part| {
            assert!(raw[at..at + part.len()] == *part, "{name}: other bytes near {at}");
            at += part.len();
        });
        assert_eq!(at, raw.len(), "{name}");
    };
    same("zlib-rs", &mut |each| zlib_rs(&z, each));
    #[cfg(unix)]
    let deflated = &z[2..z.len() - 4];
    #[cfg(unix)]
    let (has_zlib, has_compression) = (system::version().is_some(), compression(deflated, |_| ()).is_some());
    #[cfg(unix)]
    {
        if has_zlib {
            same("the system's zlib", &mut |each| system_zlib(deflated, each));
        }
        if has_compression {
            same("Compression", &mut |each| compression(deflated, each).unwrap());
        }
    }
    #[cfg(not(unix))]
    let has_zlib = false;

    let unf = Unfilter::new(cpu::level());
    let zeros = vec![0u8; rb];
    let mut kept = vec![1u8; rb * hgt];
    let mut rows: Vec<Row> = Vec::new();
    let mut whole = Vec::new();
    for round in 0..rounds {
        let mut clock = |name: &str, run: &mut dyn FnMut() -> u64| {
            let t = Instant::now();
            std::hint::black_box(run());
            let ms = t.elapsed().as_secs_f64() * 1e3;
            match rows.iter_mut().find(|r| r.name == name) {
                Some(r) => r.ms.push(ms),
                None => rows.push(Row { name: name.into(), ms: vec![ms] }),
            }
        };
        let mut n = 0u64;
        let mut count = |part: &[u8]| n += part.len() as u64;
        clock("inflate alone: DFV's loop", &mut || { own(&cut, &mut count); 0 });
        clock("inflate alone: zlib-rs", &mut || { zlib_rs(&z, &mut count); 0 });
        #[cfg(unix)]
        if has_zlib {
            clock("inflate alone: the system's zlib", &mut || { system_zlib(deflated, &mut count); 0 });
        }
        #[cfg(unix)]
        if has_compression {
            clock("inflate alone: Apple's Compression", &mut || { compression(deflated, &mut count); 0 });
        }
        clock("CRC-32 of the file", &mut || zl::crc32(0, &z) as u64);
        clock("Adler-32 of what it inflates to", &mut || zl::adler32(&raw) as u64);
        clock("reading the file's chunks (with their CRC-32)", &mut || {
            // SAFETY: as above.
            let (r, _) = unsafe { src.open() }.unwrap_or_else(|_| panic!());
            let mut r = r;
            let h = container::read_header(&mut r).unwrap();
            let store = Store::new(S, 0, Feeder::new(IdatReader::new(r, h.first_idat_len, true), S), true);
            (0..).take_while(|&k| store.get(k).is_ok()).count() as u64
        });
        clock("filters alone, into memory in use", &mut || {
            for y in 0..hgt {
                let (above, at) = kept.split_at_mut(y * rb);
                let above = if y == 0 { &zeros[..] } else { &above[(y - 1) * rb..] };
                let row = &raw[y * (rb + 1)..][..rb + 1];
                assert!(unf.row(row[0], 3, above, &row[1..], &mut at[..rb]));
            }
            0
        });
        clock("first writing to the picture's memory", &mut || {
            let fresh = vec![1u8; rb * hgt];
            std::hint::black_box(&fresh);
            0
        });
        // Every road on every machine, whatever it would choose by itself.
        for (name, threads, road, inflate) in [
            ("the whole: one thread, DFV's loop", 1, 1, 1),
            ("the whole: one thread, the system's zlib", 1, 1, 2),
            ("the whole: a helper inflates", 2, 2, 0),
            ("the whole: 2 workers", 2, 3, 0),
            ("the whole: all workers", 16, 3, 0),
            ("the whole: as DFV opens it", 0, 0, 0),
        ] {
            if (threads > 1 && pool().current_num_threads() < 4) || (inflate == 2 && !has_zlib) {
                continue;
            }
            // (the picture's memory is new each time, as when a file is opened)
            let mut out: Vec<u8> = Vec::with_capacity(rb * hgt);
            let mut units = 0;
            clock(name, &mut || {
                let job = Job {
                    out: out.as_mut_ptr(),
                    stride: rb as isize,
                    step: 3,
                    width: w,
                    height: hgt,
                    page: [0; 3],
                    more: None,
                    threads,
                    band_rows: 128,
                    // SAFETY: no flag, no callback.
                    watch: unsafe { Watch::new(std::ptr::null(), None, std::ptr::null_mut()) },
                    level: cpu::level(),
                    knobs: Knobs { road, inflate, ..Knobs::default() },
                };
                // SAFETY: room for every row; the level is this CPU's.
                assert!(matches!(unsafe { decode(&src, &job, &mut 0) }, Ok(true)), "{name}");
                units = LAST_UNITS.with(|u| u.get());
                0
            });
            // SAFETY: the decode wrote every row.
            unsafe { out.set_len(rb * hgt) };
            assert!(out == kept, "{name}: other pixels");
            if round == 0 {
                whole.push((name, units));
            }
        }
    }
    for r in &mut rows {
        r.ms.sort_by(f64::total_cmp);
        let units = whole.iter().find(|(n, _)| *n == r.name).map_or(String::new(), |(_, u)| format!(", {u} pieces inflated ahead"));
        println!("PNG time, {title}: {:<46} {:7.1} ms ({:.1} to {:.1}){units}", r.name, r.ms[r.ms.len() / 2], r.ms[0], r.ms[r.ms.len() - 1]);
    }
}
