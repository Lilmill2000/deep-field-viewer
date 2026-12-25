//! P6-F12. The two readers, jxr-native and Windows' codec, against each other:
//! every fixture and what both writers write. (tests/jxr.rs has what one
//! reader is enough for, tests/rare.rs and tests/wic.rs what Python shows.)

use super::*;

#[test]
fn short_jxr_directories_count_as_cut() {
    assert!(cut_short(b"II\xbc\x01"));
    assert!(cut_short(b"II\xbc\x01\x08\0\0\0\x01\0"));
}

#[test]
fn samples_are_picked_in_place() {
    assert_eq!(pick(vec![1u8, 2, 3, 4, 5, 6, 7, 8], 4, &[2, 1, 0]), [3, 2, 1, 7, 6, 5]);
    assert_eq!(pick(vec![1u16, 2, 3, 4], 4, &[2, 1, 0, 3]), [3, 2, 1, 4]);
    assert_eq!(pick(vec![1u8, 2, 3, 4], 2, &[0]), [1, 3]);
    assert_eq!(pick(vec![1u8, 2, 3], 3, &[0, 1, 2]), [1, 2, 3]);
}

/// What the library works in, against what it was measured to take besides the
/// picture (MB, 2026-12-22): on 1, 4 and 32 threads, by our encoder in tiles of 256
/// x 256, or by jxrlib in one.
#[test]
fn the_library_s_memory_is_told() {
    let l = Layout::of(&[0x24, 0xC3, 0xDD, 0x6F, 0x03, 0x4E, 0xFE, 0x4B, 0xB1, 0x85, 0x3D, 0x77, 0x76, 0x8D, 0xC9, 0x0C]).unwrap();
    assert_eq!((l.stored(), l.peak(false), l.peak(true)), (3, 6, 6));
    // (MB that `measure_what_it_takes` found, the more of lossy and lossless: on this thread, and with a pool of 4 and
    // of 32 threads. P6-W5b's review: that of 16 bits with opacity wasn't measured, and was ended by a limit.)
    let (rgb, rgba16) = (PixelFormat::U8(ChannelLayout::Rgb), PixelFormat::U16(ChannelLayout::Rgba));
    // (The files were of tiles 256 or 512 pixels tall, or of none.)
    for (w, h, format, tall, one, four, most) in [
        (5202, 3464, rgb, 256, 7.7, 73.4, 174.0),
        (5202, 3464, rgb, 0, 6.5, 23.0, 23.0),
        (20808, 1200, rgb, 256, 26.0, 106.0, 119.0),
        (1300, 13856, rgb, 256, 1.7, 23.0, 162.0),
        (2600, 1700, rgb, 256, 3.3, 45.0, 62.0),
        (1000, 700, rgb, 256, 1.8, 11.7, 12.0),
        (5202, 3464, rgb, 512, 7.7, 73.2, 178.0),
        (20000, 1200, rgb, 512, 26.2, 104.0, 122.1),
        (1300, 13856, rgb, 512, 1.0, 22.9, 167.9),
        (3000, 2200, rgb, 512, 4.3, 38.7, 92.5),
        (1000, 700, rgb, 512, 1.8, 10.6, 14.5),
        (5202, 3464, rgba16, 512, 9.9, 98.6, 135.0),
        (20000, 1200, rgba16, 512, 33.6, 134.2, 156.1),
        (9000, 2400, rgba16, 512, 15.8, 83.9, 181.9),
        (1300, 13856, rgba16, 512, 2.7, 30.2, 150.5),
        (3000, 2200, rgba16, 512, 6.1, 52.6, 122.7),
        (1000, 700, rgba16, 512, 2.5, 15.3, 18.2),
    ] {
        let small = tiny(format);
        let small_told = told(&small, Budget { ram: 1 << 30, workers: 1 }).unwrap();
        let mut p = planned(&small, &small_told, &small_told.layout.unwrap(), format, 0).unwrap();
        p.parsed.headers.image.tile_heights_mb = if tall > 0 { vec![(tall / 16) as _; (h as usize).div_ceil(tall) - 1] } else { vec![] };
        let t = Told { width: w, height: h, ..small_told };
        for (threads, took) in [(1, one), (4, four), (32, most)] {
            let says = p.works_in(&t, threads) as f64 / 1e6;
            // (On one thread it is up to 0.8 MB more in one run than in another; `decode` asks for 6 MB besides.)
            let besides = if threads == 1 { 0.8 } else { 0.0 };
            assert!(says + besides >= took && says <= 2.0 * took + 1.0, "{w} x {h}, {format:?}, {threads} threads: {says} for {took}");
        }
    }
}

/// What a decode commits beside its picture, and what `works_in` says of it. One of the
/// kinds (8 bits, 16 bits with opacity; lossy or not) for each process:
/// `JXR=5202x3464,rgba16,lossless,32 cargo test ... measure_what_it_takes -- --ignored --nocapture`
#[cfg(windows)]
#[test]
#[ignore = "measures"]
fn measure_what_it_takes() {
    #[link(name = "kernel32")]
    extern "system" {
        fn K32GetProcessMemoryInfo(process: isize, to: *mut [usize; 9], size: u32) -> i32;
    }
    // (PagefileUsage and its peak: PROCESS_MEMORY_COUNTERS.)
    let commit = || {
        let mut c = [0usize; 9];
        assert!(unsafe { K32GetProcessMemoryInfo(-1, &mut c, 72) } != 0);
        (c[7] as f64 / 1e6, c[8] as f64 / 1e6)
    };
    let asked = std::env::var("JXR").unwrap();
    let asked: Vec<&str> = asked.split(',').collect();
    let (w, h) = asked[0].split_once('x').unwrap();
    let (w, h, threads): (usize, usize, usize) = (w.parse().unwrap(), h.parse().unwrap(), asked[3].parse().unwrap());
    let (n, deep) = if asked[1] == "rgba16" { (4, true) } else { (3, false) };
    let value = |i: usize| {
        let (x, y) = (i / n % w, i / n / w);
        let wave = ((x as f32 / 90.0).sin() * (y as f32 / 70.0).cos() + 1.0) * 28_000.0;
        (wave as u32 + (i as u32).wrapping_mul(2_654_435_761) % 4096).min(65_535) as u16
    };
    let request = if asked[2] == "lossless" { jxr_core::EncodeRequest::lossless() } else { jxr_core::EncodeRequest::quality(90) };
    let data = {
        let (deep_px, px): (Vec<u16>, Vec<u8>) =
            if deep { ((0..w * h * n).map(value).collect(), vec![]) } else { (vec![], (0..w * h * n).map(|i| (value(i) >> 8) as u8).collect()) };
        let (format, samples) = if deep {
            (PixelFormat::U16(ChannelLayout::Rgba), jxr_core::SourceSamples::U16(&deep_px))
        } else {
            (PixelFormat::U8(ChannelLayout::Rgb), jxr_core::SourceSamples::U8(&px))
        };
        let image = jxr_core::SourceImage::new(w as u32, h as u32, format, samples).unwrap();
        // (On this thread: what it takes is to be the decode's alone.)
        jxr_native::encode_annex_a(&image, &request, CpuCapabilities::detect().on_calling_thread()).unwrap()
    };
    let t = told(&data, Budget { ram: 1 << 40, workers: 1 }).unwrap();
    let l = t.layout.unwrap();
    let p = planned(&data, &t, &l, l.format, 0).unwrap();
    let mut out8 = vec![0u8; if deep { 0 } else { w * h * n }];
    let mut out16 = vec![0u16; if deep { w * h * n } else { 0 }];
    // (The encoder's peak is passed first: the decode's is above it by so much.)
    let before = commit();
    let held: Vec<u8> = Vec::with_capacity(((before.1 - before.0) * 1e6) as usize);
    let before = commit();
    p.decode(&data, &t, if deep { DecodedSamplesMut::U16(&mut out16) } else { DecodedSamplesMut::U8(&mut out8) }, threads).unwrap();
    println!("{asked:?}: took {:.1} says {:.1}", commit().1 - before.0, p.works(&t, threads) as f64 / 1e6);
    drop(held);
}

/// A picture of 40 x 33 pixels.
fn tiny(format: PixelFormat) -> Vec<u8> {
    let v: Vec<u8> = (0..40 * 33 * 3u32).map(|i| (i * 7 % 251) as u8).collect();
    let deep: Vec<u16> = (0..40 * 33 * 4u32).map(|i| (i * 7 % 65_521) as u16).collect();
    let samples = if matches!(format, PixelFormat::U16(_)) { jxr_core::SourceSamples::U16(&deep) } else { jxr_core::SourceSamples::U8(&v) };
    let image = jxr_core::SourceImage::new(40, 33, format, samples).unwrap();
    jxr_native::encode_annex_a(&image, &jxr_core::EncodeRequest::lossless(), CpuCapabilities::detect().on_calling_thread()).unwrap()
}

/// A size that so few bytes can't hold is refused by every reader before it
/// takes memory for it; one that isn't the picture's own, too.
#[test]
fn a_size_that_can_t_be_true_takes_no_time() {
    let sound = tiny(PixelFormat::U8(ChannelLayout::Rgb));
    let budget = Budget { ram: 1 << 40, workers: 4 };
    let picture = tags(&sound).unwrap().iter().find(|t| t.0 == 0xBCC0).unwrap().3 as usize;
    // (The directory's words alone, and the picture's with them.)
    for both in [false, true] {
        let mut data = sound.clone();
        let (w, h) = (65535u32, 60000u32);
        for (tag, side) in [(0xBC80u16, w), (0xBC81, h)] {
            let at = 10 + 12 * tags(&data).unwrap().iter().position(|t| t.0 == tag).unwrap();
            data[at + 2..at + 12].copy_from_slice(&[&4u16.to_le_bytes()[..], &1u32.to_le_bytes(), &side.to_le_bytes()].concat());
        }
        if both {
            data[picture + 12..][..4].copy_from_slice(&[(w - 1).to_be_bytes()[2..].to_vec(), (h - 1).to_be_bytes()[2..].to_vec()].concat());
        }
        let started = std::time::Instant::now();
        for (name, read) in readers(&data, budget) {
            let Err(Refused::Error(e)) = read() else { panic!("{name} reads it") };
            assert_eq!(e.kind, crate::ErrorKind::Damaged, "{name}: {e:?}");
        }
        assert!(started.elapsed().as_millis() < 500, "{:?}", started.elapsed());
    }
    let sound = told(&sound, budget).unwrap();
    assert_eq!((sound.width, sound.height), (40, 33));
}

#[cfg(windows)]
mod both {
    use std::sync::atomic::AtomicI32;

    use jxr_core::{ChromaSampling, EncodeRequest, SourceImage, SourceSamples};

    use super::*;
    use crate::export::extra::{self, Page, Pixels};
    use crate::export::geometry::View;
    use crate::rich::{Picture, Samples};

    const PLENTY: Budget = Budget { ram: 64 << 30, workers: 4 };

    /// The numbers of a picture, and how they are to be taken.
    fn told(got: &Got) -> (usize, usize, usize, Option<u8>, Option<Vec<u8>>, Vec<f64>) {
        let a = &got.array;
        let numbers = match &a.values {
            Values::U8(v) => v.iter().map(|&v| v as f64).collect(),
            Values::U16(v) | Values::F16(v) => v.iter().map(|&v| v as f64).collect(),
            Values::U32(v) => v.iter().map(|&v| v as f64).collect(),
            Values::F32(v) => v.iter().map(|&v| if v.is_nan() { -1e30 } else { v as f64 }).collect(),
        };
        (a.width, a.height, a.channels, got.bits, got.icc.clone(), numbers)
    }

    /// The most that a number differs by; everything else is the same.
    fn apart(name: &str, data: &[u8]) -> Result<f64, String> {
        let library = read(data, PLENTY, true).map_err(|e| format!("jxr-native: {e:?}"))?;
        let windows = wic::read(data, PLENTY).map_err(|e| format!("Windows: {e:?}"))?;
        let (l, w) = (told(&library), told(&windows));
        assert_eq!((l.0, l.1, l.2, l.3, &l.4), (w.0, w.1, w.2, w.3, &w.4), "{name}");
        assert_eq!(l.5.len(), w.5.len(), "{name}");
        Ok(l.5.iter().zip(&w.5).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max))
    }

    #[test]
    fn every_fixture_reads_the_same() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures");
        let mut names: Vec<String> = std::fs::read_dir(dir).expect("run make.py").map(|e| e.unwrap().path().display().to_string()).collect();
        names.retain(|n| n.ends_with(".jxr"));
        names.sort();
        let (mut same, mut refused) = (0, Vec::new());
        for path in &names {
            let name = std::path::Path::new(path).file_name().unwrap().to_str().unwrap();
            match apart(name, &std::fs::read(path).unwrap()) {
                Ok(most) => {
                    assert_eq!(most, 0.0, "{name}");
                    same += 1;
                }
                Err(why) => refused.push((name.to_string(), why)),
            }
        }
        println!("{same} the same; {refused:#?}");
        let by = |who: &str| refused.iter().filter(|r| r.1.starts_with(who)).map(|r| r.0.as_str()).collect::<Vec<_>>();
        assert_eq!(by("Windows"), ["jxr_float32_rgb.jxr", "jxr_uint8_rgba.jxr"]);
        assert_eq!(
            by("jxr-native"),
            [
                "jxr_cut.jxr", "jxr_dir_cut100.jxr", "jxr_dir_cut60.jxr", "jxr_half_rgba_cut.jxr", "jxr_junk_pixels.jxr", "jxr_nch9a_uint16.jxr",
                "wic_jxr_cut.jxr"
            ]
        );
        assert!(same >= 40, "{same}");
    }

    /// Slow changes, edges and a little grain.
    fn photo(w: usize, h: usize) -> Vec<f32> {
        let mut v = Vec::with_capacity(w * h * 3);
        let mut dice = 1u32;
        for y in 0..h {
            for x in 0..w {
                dice = dice.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let grain = (dice >> 24) as f32 / 255.0 * 0.04;
                let edge = ((x / 97 + y / 61) % 3) as f32 * 0.12;
                let base = 0.35 + 0.2 * (x as f32 / 71.0).sin() * (y as f32 / 43.0).cos();
                v.extend([base + edge + grain, base * 0.8 + edge + grain * 0.7, 0.15 + base * 0.5 + grain]);
            }
        }
        v
    }

    fn made(page: &Page) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        extra::jxr::write(page, &mut out).unwrap();
        out.into_inner()
    }

    /// What we write, of every sort: the same in both readers, and without loss
    /// what went in.
    #[test]
    fn what_is_written_reads_the_same() {
        for (w, h) in [(1, 1), (1, 40), (40, 1), (15, 17), (16, 16), (33, 31), (300, 211), (1100, 530)] {
            let light = photo(w, h);
            let with = |alpha: bool| -> Vec<f32> {
                let clear = |i: usize| (i % 97) as f32 / 96.0;
                light.chunks_exact(3).enumerate().flat_map(|(i, p)| [p[0], p[1], p[2], clear(i)].into_iter().take(3 + alpha as usize)).collect()
            };
            let bytes: Vec<u8> = with(false).iter().map(|v| (v * 255.0) as u8).collect();
            let grey: Vec<u8> = bytes.chunks_exact(3).flat_map(|p| [p[1]; 3]).collect();
            let rich = |alpha: bool, samples: Samples| Picture { width: w as u32, height: h as u32, alpha, samples };
            let whole = |v: Vec<f32>| Samples::U16(v.iter().map(|v| (v * 65535.0) as u16).collect());
            let pictures = [
                rich(true, Samples::U8(with(true).iter().map(|v| (v * 255.0) as u8).collect())),
                rich(false, whole(with(false))),
                rich(true, whole(with(true))),
                rich(false, Samples::F32(with(false).iter().map(|v| v * 3.0).collect())),
                rich(true, Samples::F32(with(true).iter().map(|v| v * 3.0).collect())),
            ];
            let view = |data| Pixels::Plain(View { data, stride: w * 3, w: w as u32, h: h as u32 });
            let mut all = vec![("colour", view(&bytes)), ("grey", view(&grey))];
            all.extend(["8 bit, clear", "16 bit", "16 bit, clear", "half", "half, clear"].into_iter().zip(pictures.iter().map(Pixels::Rich)));
            for (what, pixels) in all {
                for quality in [100, 90, 40, 1] {
                    let name = format!("{w} x {h}, {what}, quality {quality}");
                    let data = made(&Page { quality, threads: 4, ..Page::new(pixels) });
                    assert_eq!(apart(&name, &data), Ok(0.0), "{name}");
                    if quality < 100 {
                        continue;
                    }
                    let got = told(&read(&data, PLENTY, true).unwrap()).5;
                    let want: Vec<f64> = match pixels {
                        Pixels::Plain(v) if what == "grey" => v.data.iter().step_by(3).map(|&v| v as f64).collect(),
                        Pixels::Plain(v) => v.data.iter().map(|&v| v as f64).collect(),
                        Pixels::Rich(p) => match &p.samples {
                            Samples::U8(v) => v.iter().map(|&v| v as f64).collect(),
                            Samples::U16(v) => v.iter().map(|&v| v as f64).collect(),
                            Samples::F32(v) => v.iter().map(|&v| exr::prelude::f16::from_f32(v).to_bits() as f64).collect(),
                        },
                    };
                    assert!(got == want, "{name}: other numbers");
                }
            }
        }
    }

    /// Windows' encoder, which writes lossy files on a small PC: read the same by
    /// both, and about as good as the library's of the same quality.
    #[test]
    fn windows_encoder_s_files_read_the_same() {
        let loss = |a: &[f64], b: &[u8]| a.iter().zip(b).map(|(a, &b)| (a - b as f64).powi(2)).sum::<f64>() / b.len() as f64;
        for (w, h) in [(1, 1), (7, 40), (40, 7), (16, 16), (33, 31), (300, 211), (1100, 530)] {
            let colour: Vec<u8> = photo(w, h).iter().map(|v| (v * 255.0) as u8).collect();
            let grey: Vec<u8> = colour.iter().skip(1).step_by(3).copied().collect();
            for (v, n) in [(&colour, 3), (&grey, 1)] {
                let mut before = f64::INFINITY;
                for quality in [0.23, 0.58, 0.9, 0.96] {
                    let name = format!("{w} x {h}, {n} channels, {quality}");
                    let told_rows = std::sync::Mutex::new(Vec::new());
                    let rows = |y| told_rows.lock().unwrap().push(y);
                    let (id, picture) = wic::encoded(v, [w, h, w * n], n == 1, quality, &AtomicI32::new(0), &rows).expect("Windows' encoder");
                    assert_eq!(told_rows.lock().unwrap().last(), Some(&(h as u32)), "{name}");
                    assert_eq!(id[15], if n == 1 { 0x08 } else { 0x0D }, "{name}: the layout it was given");
                    let written = jxr_native::write_annex_a(&picture, &jxr_native::AnnexAWriteOptions::new(w as u32, h as u32, id)).unwrap();
                    assert_eq!(apart(&name, &written), Ok(0.0), "{name}");
                    let got = loss(&told(&read(&written, PLENTY, true).unwrap()).5, v);
                    assert!(got <= before * 1.02 + 0.05, "{name}: {got} after {before}");
                    before = got;
                }
            }
            let stop = AtomicI32::new(1);
            assert!(wic::encoded(&colour, [w, h, w * 3], false, 0.9, &stop, &|_| ()).is_none(), "stopped");
        }
    }

    /// Who reads a picture with all CPUs for it, and with a few while others are
    /// converted beside it: the same pixels, and the memory that takes is told.
    #[test]
    fn with_few_cpus_for_each_windows_codec_reads() {
        const LIBRARY_FIRST: [&str; 2] = [LIBRARY, wic::NAME];
        const WINDOWS_FIRST: [&str; 2] = [wic::NAME, LIBRARY];
        let (w, h) = (1700, 900);
        let v: Vec<u8> = photo(w, h).iter().map(|v| (v * 255.0) as u8).collect();
        let view = Pixels::Plain(View { data: &v, stride: w * 3, w: w as u32, h: h as u32 });
        let path = std::env::temp_dir().join(format!("dfv-jxr-share-{}.jxr", std::process::id()));
        // SAFETY: the whole frame, loaded and kept while it is read.
        let pixels = |f: &crate::Frame| unsafe { std::slice::from_raw_parts(f.as_ptr(), w * h * 3) }.to_vec();
        let pc_has_few = dfv_core::api::usable_cpus() < FEW_CPUS;
        let image = SourceImage::new(w as u32, h as u32, PixelFormat::U8(ChannelLayout::Rgb), SourceSamples::U8(&v)).unwrap();
        let halved = EncodeRequest::quality(79).with_chroma_sampling(ChromaSampling::Cs420);
        let halved = jxr_native::encode_annex_a(&image, &halved, CpuCapabilities::detect().on_calling_thread()).unwrap();
        for (what, data, until) in [
            ("lossy", made(&Page { quality: 90, threads: 8, ..Page::new(view) }), 8),
            ("lossless", made(&Page { quality: 100, threads: 8, ..Page::new(view) }), 2),
            ("half the colour", halved, 0),
        ] {
            let few = pc_has_few && what != "lossless";
            std::fs::write(&path, &data).unwrap();
            let open = |cpus| crate::Store::open_how(&path, PLENTY, crate::How { cpus, ..crate::How::default() }).unwrap();
            let (alone, _) = open(0).load_frame().unwrap();
            for cpus in [0, 1, 2, 7, 8, 28] {
                let windows = few || (1..until).contains(&cpus);
                assert_eq!(order(&data, cpus), if windows { WINDOWS_FIRST } else { LIBRARY_FIRST }, "{what}, {cpus} CPUs");
                let store = open(cpus);
                assert_eq!(store.spreads(), !windows && several(cpus, ONE_EACH) && dfv_core::api::pool_threads() > 1, "{what}, {cpus} CPUs");
                let holds = store.holds();
                let bounds = if windows || !several(cpus, ONE_EACH) { 2 << 20..10 << 20 } else { 12 << 20..70 << 20 };
                assert!(bounds.contains(&holds), "{what}, {cpus} CPUs: {holds}");
                let (frame, outcome) = store.load_frame().unwrap();
                assert!(pixels(&frame) == pixels(&alone), "{what}, {cpus} CPUs: other pixels");
                assert_eq!(outcome.how, format!("JPEG XR via {}", if windows { wic::NAME } else { LIBRARY }));
            }
        }
        let _ = std::fs::remove_file(&path);
    }

    /// Which files the library reads on any PC.
    #[test]
    fn without_loss_a_file_is_dense() {
        for (w, h) in [(31, 40), (700, 500)] {
            let v: Vec<u8> = photo(w, h).iter().map(|v| (v * 255.0) as u8).collect();
            for (quality, is) in [(100, true), (40, false)] {
                let data = made(&Page { quality, ..Page::new(Pixels::Plain(View { data: &v, stride: w * 3, w: w as u32, h: h as u32 })) });
                assert_eq!(dense(&data), is, "{w} x {h}, quality {quality}: {} bytes", data.len());
            }
        }
        assert!(!dense(b"II\xBC\x01"));
    }

    /// A crop is coded from the larger picture's rows, and of what lies beside it
    /// there nothing gets into the file.
    #[test]
    fn what_was_cropped_away_is_not_in_the_file() {
        let (w, h) = (2101, 407);
        for n in [3, 1] {
            let mut v: Vec<u8> = photo(w + 60, h).iter().map(|v| (v * 255.0) as u8).step_by(if n == 1 { 3 } else { 1 }).collect();
            let stride = (w + 60) * n;
            let code = |v: &[u8], stride| wic::encoded(v, [w, h, stride], n == 1, 0.8, &AtomicI32::new(0), &|_| ()).unwrap().1;
            let alone: Vec<u8> = v.chunks_exact(stride).flat_map(|row| &row[..w * n]).copied().collect();
            let want = code(&alone, w * n);
            // (The last row ends with its pixels, as a crop's does.)
            let upto = v.len() - 60 * n;
            assert!(code(&v[..upto], stride) == want, "{n} channels");
            v.chunks_exact_mut(stride).for_each(|row| row[w * n..].fill(77));
            assert!(code(&v[..upto], stride) == want, "{n} channels, other pixels beside it");
        }
    }

    /// Colour stored at half its size, as jxrlib writes it at a low quality: the
    /// two put the missing in differently (PHASE6_DESIGN 5.3).
    #[test]
    fn halved_colour_differs_a_little() {
        let (w, h) = (640, 480);
        let v: Vec<u8> = photo(w, h).iter().map(|v| (v * 255.0) as u8).collect();
        for (sampling, most) in [(ChromaSampling::Cs420, 14.0), (ChromaSampling::Cs422, 14.0)] {
            // (Of other pictures and without the overlap up to 35: PHASE6_DESIGN 5.3.)
            let format = PixelFormat::U8(ChannelLayout::Rgb);
            let image = SourceImage::new(w as u32, h as u32, format, SourceSamples::U8(&v)).unwrap();
            let request = EncodeRequest::quality(79).with_chroma_sampling(sampling);
            let data = jxr_native::encode_annex_a(&image, &request, CpuCapabilities::detect().on_calling_thread()).unwrap();
            let got = apart("halved", &data).unwrap();
            println!("{sampling:?}: up to {got}");
            assert!(got <= most, "{sampling:?}: {got}");
        }
    }

    /// The directory's word on how the picture is turned is followed, as
    /// Windows' codec has it.
    #[test]
    fn a_turned_picture_is_upright_for_both() {
        let (w, h) = (48, 32);
        let v: Vec<u8> = photo(w, h).iter().map(|v| (v * 255.0) as u8).collect();
        let page = Page { quality: 100, ..Page::new(Pixels::Plain(View { data: &v, stride: w * 3, w: w as u32, h: h as u32 })) };
        let mut data = made(&page);
        let at = data.windows(2).position(|b| b == [0x02, 0xBC]).unwrap();
        let path = std::env::temp_dir().join(format!("dfv-jxr-turned-{}.jxr", std::process::id()));
        for code in 0..8 {
            data[at + 8] = code;
            assert_eq!(tags(&data).unwrap().iter().find(|t| t.0 == 0xBC02).unwrap().3, code as u32);
            assert_eq!(apart(&format!("turned by {code}"), &data), Ok(0.0), "{code}");
            // And through the whole engine.
            std::fs::write(&path, &data).unwrap();
            let store = crate::Store::open(&path, PLENTY).unwrap();
            let frame = store.load_frame().unwrap();
            drop(frame);
            assert_eq!((store.header().width, store.header().height), if code < 4 { (48, 32) } else { (32, 48) });
        }
        let _ = std::fs::remove_file(&path);
    }
}
