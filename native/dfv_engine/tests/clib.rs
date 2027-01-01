//! P5-3a: the C and C++ libraries `native\build_app.ps1 -Deps` builds, and
//! `build_deps.py` on Linux and macOS (P6-S3; PHASE5_DESIGN 3.3, 3.4,
//! PHASE6_DESIGN 7.1), and libjpeg-turbo, which cargo builds. For each: it
//! is the version `sources.toml` names; the hand-written structs have the
//! layout its headers give; it encodes or decodes a small picture; damaged
//! input gives an error, not a crash, and so does memory that runs out,
//! libjxl's C++ exceptions included. And its switch works: held to AVX2,
//! SSE4.1 or SSE2 by `DFV_SIM_CPU`, the code it really dispatched to (read
//! from its own tables after the work) is no better than that, and the
//! pictures are the same. On Arm nothing is held: there each of them must
//! have used NEON or better.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::mem::{offset_of, size_of, zeroed};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use dfv_engine::clib::{aom, dav1d, jxl, lzma, openjpeg, webp};

#[cfg(windows)]
#[path = "common/job.rs"]
mod job;
#[cfg(target_os = "linux")]
#[path = "common/job_linux.rs"]
mod job;

/// As `dfv_app` has it (main.rs): what is small and refused is answered from what is held
/// back. (On Windows on Arm the C libraries take from the same heap as Rust, and empty it;
/// GitHub, 2026-12-29: 288 and 600 bytes were refused, which ended the child. Linux and
/// macOS: `job`.)
#[cfg(windows)]
#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;

const W: usize = 32;
const H: usize = 20;

/// 32x20 RGB: red x*8, green y*8, blue x*y.
fn picture() -> Vec<u8> {
    (0..H).flat_map(|y| (0..W).flat_map(move |x| [(x * 8) as u8, (y * 8) as u8, (x * y) as u8])).collect()
}

/// A bigger one with detail in it, so that every block size and transform is used: `w` x `h` x 3.
fn busy(w: usize, h: usize) -> Vec<u8> {
    let mut seed = 1u32;
    let mut px = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let noise = (seed >> 27) as f32 * if x > w / 2 { 1.0 } else { 0.1 };
            let wave = ((x * x + y * 3) as f32 / 90.0).sin() * 50.0;
            px.push((90.0 + wave + noise + (x / 9 % 2) as f32 * 40.0) as u8);
            px.push((60.0 + y as f32 / h as f32 * 150.0 + noise) as u8);
            px.push((128.0 - wave + ((x / 16 + y / 16) % 2) as f32 * 60.0) as u8);
        }
    }
    px
}

fn text(p: *const c_char) -> String {
    assert!(!p.is_null());
    // SAFETY: the libraries' version strings are constants.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().trim().trim_start_matches('v').to_string()
}

/// The version `sources.toml` names for a library.
fn wanted(name: &str) -> String {
    let list = include_str!("../../third_party/sources.toml").replace('\r', "");
    let table = list.split("[[source]]").find(|t| t.contains(&format!("\nname = \"{name}\"\n"))).expect(name);
    table.lines().find_map(|l| l.strip_prefix("version = \"")).unwrap().trim_end_matches('"').to_string()
}

#[test]
fn versions_are_the_approved_ones() {
    let split = |v: u32, by: u32| format!("{}.{}.{}", v / by / by, v / by % by, v % by);
    // SAFETY: none of these takes anything.
    unsafe {
        assert_eq!(text(dav1d::dav1d_version()), wanted("dav1d"));
        assert_eq!(split(jxl::JxlDecoderVersion(), 1000), wanted("libjxl"));
        assert_eq!(split(jxl::JxlEncoderVersion(), 1000), wanted("libjxl"));
        assert_eq!(split(webp::WebPGetEncoderVersion() as u32, 256), wanted("libwebp"));
        assert_eq!(text(aom::aom_codec_version_str()), wanted("libaom"));
        assert_eq!(text(openjpeg::opj_version()), wanted("openjpeg"));
        assert_eq!(text(lzma::lzma_version_string()), wanted("xz"));
    }
}

// ---- layouts ----------------------------------------------------------------------------------

#[link(name = "dfv_probe_dav1d", kind = "static", modifiers = "-bundle")]
extern "C" {
    fn dfv_probe_dav1d_layout(out: *mut usize) -> usize;
    fn dfv_probe_dav1d_level(c: *const dav1d::Context) -> c_int;
}
#[link(name = "dfv_probe_aom", kind = "static", modifiers = "-bundle")]
extern "C" {
    fn dfv_probe_aom_layout(out: *mut usize) -> usize;
    fn dfv_probe_aom_abi() -> c_int;
    fn dfv_probe_aom_level() -> c_int;
}
/// libaom calls `aom_shim.c`, which stands before it in the linker's list: something here must ask for
/// the shim first. With `lto = "fat"` nothing else does, as this file calls libaom without the engine.
#[used]
static SHIM: unsafe extern "C" fn(aom::Spread, aom::Take, unsafe extern "C" fn(*mut i64) -> c_int, extern "C" fn(c_int, c_int)) =
    aom::dfv_aom_hooks;
#[link(name = "dfv_probe_jxl", kind = "static", modifiers = "-bundle")]
extern "C" {
    fn dfv_probe_jxl_layout(out: *mut usize) -> usize;
    fn dfv_probe_hwy_level() -> c_int;
    fn dfv_probe_jxl_throws(runner: *const jxl::Runner, at: c_int, done: *mut c_int) -> c_int;
}
#[link(name = "dfv_probe_openjp2", kind = "static", modifiers = "-bundle")]
extern "C" {
    fn dfv_probe_openjp2_layout(out: *mut usize) -> usize;
}

/// What the C compiler found.
fn layout(f: unsafe extern "C" fn(*mut usize) -> usize) -> Vec<usize> {
    let mut v = [0usize; 64];
    // SAFETY: each probe writes about 20 numbers.
    let n = unsafe { f(v.as_mut_ptr()) };
    v[..n].to_vec()
}

#[test]
fn structs_have_the_layout_of_the_headers() {
    use dav1d::{Data, DataProps, Picture, SequenceHeader, Settings};
    assert_eq!(
        layout(dfv_probe_dav1d_layout),
        [
            size_of::<Settings>(), offset_of!(Settings, n_threads), offset_of!(Settings, max_frame_delay),
            offset_of!(Settings, frame_size_limit), offset_of!(Settings, allocator), offset_of!(Settings, logger),
            offset_of!(Settings, strict_std_compliance), offset_of!(Settings, decode_frame_type),
            size_of::<DataProps>(), size_of::<Data>(), offset_of!(Data, sz), offset_of!(Data, m),
            size_of::<Picture>(), offset_of!(Picture, data), offset_of!(Picture, stride), offset_of!(Picture, p),
            offset_of!(Picture, m), offset_of!(Picture, content_light), offset_of!(Picture, owner),
            offset_of!(Picture, allocator_data),
            size_of::<SequenceHeader>(), offset_of!(SequenceHeader, max_width), offset_of!(SequenceHeader, max_height),
            offset_of!(SequenceHeader, layout), offset_of!(SequenceHeader, primaries), offset_of!(SequenceHeader, transfer),
            offset_of!(SequenceHeader, matrix), offset_of!(SequenceHeader, chroma_position),
            offset_of!(SequenceHeader, high_depth), offset_of!(SequenceHeader, full_range),
        ],
        "dav1d"
    );
    use aom::{Codec, EncoderConfig, Image, Packet};
    assert_eq!(
        layout(dfv_probe_aom_layout),
        [
            size_of::<Codec>(), size_of::<EncoderConfig>(), offset_of!(EncoderConfig, g_threads),
            offset_of!(EncoderConfig, g_w), offset_of!(EncoderConfig, g_limit),
            offset_of!(EncoderConfig, g_bit_depth), offset_of!(EncoderConfig, g_lag_in_frames),
            offset_of!(EncoderConfig, rc_end_usage), offset_of!(EncoderConfig, rc_min_quantizer),
            offset_of!(EncoderConfig, monochrome), offset_of!(EncoderConfig, encoder_cfg),
            size_of::<Image>(), offset_of!(Image, monochrome), offset_of!(Image, d_w),
            offset_of!(Image, planes), offset_of!(Image, stride), offset_of!(Image, img_data),
            offset_of!(Image, fb_priv), size_of::<Packet>(), offset_of!(Packet, frame.buf),
            offset_of!(Packet, frame.sz),
        ],
        "libaom"
    );
    // SAFETY: returns a constant.
    assert_eq!(unsafe { dfv_probe_aom_abi() }, aom::ENCODER_ABI);
    use jxl::{BasicInfo, BitDepth, ChunkedInput, ColorEncoding, ExtraChannelInfo, MemoryManager, OutputProcessor, PixelFormat};
    assert_eq!(
        layout(dfv_probe_jxl_layout),
        [
            size_of::<BasicInfo>(), offset_of!(BasicInfo, xsize), offset_of!(BasicInfo, bits_per_sample),
            offset_of!(BasicInfo, uses_original_profile), offset_of!(BasicInfo, orientation),
            offset_of!(BasicInfo, num_color_channels), offset_of!(BasicInfo, alpha_bits),
            offset_of!(BasicInfo, preview), offset_of!(BasicInfo, animation), offset_of!(BasicInfo, intrinsic_xsize),
            offset_of!(BasicInfo, padding), size_of::<PixelFormat>(), offset_of!(PixelFormat, data_type),
            offset_of!(PixelFormat, endianness), offset_of!(PixelFormat, align), size_of::<ColorEncoding>(),
            offset_of!(ColorEncoding, white_point_xy), offset_of!(ColorEncoding, transfer_function),
            offset_of!(ColorEncoding, gamma), offset_of!(ColorEncoding, rendering_intent),
            size_of::<BitDepth>(), offset_of!(BitDepth, bits_per_sample), size_of::<ExtraChannelInfo>(),
            offset_of!(ExtraChannelInfo, alpha_premultiplied), offset_of!(ExtraChannelInfo, cfa_channel),
            size_of::<MemoryManager>(), offset_of!(MemoryManager, free), size_of::<ChunkedInput>(),
            offset_of!(ChunkedInput, data_at), offset_of!(ChunkedInput, release), size_of::<OutputProcessor>(),
            offset_of!(OutputProcessor, seek), offset_of!(OutputProcessor, set_finalized_position),
        ],
        "libjxl"
    );
    use openjpeg::{Component, DecoderParameters};
    type Jp2 = openjpeg::Image;
    assert_eq!(
        layout(dfv_probe_openjp2_layout),
        [
            size_of::<DecoderParameters>(), offset_of!(DecoderParameters, infile),
            offset_of!(DecoderParameters, decod_format), offset_of!(DecoderParameters, flags),
            size_of::<Component>(), offset_of!(Component, prec), offset_of!(Component, sgnd),
            offset_of!(Component, data), offset_of!(Component, alpha), size_of::<Jp2>(), offset_of!(Jp2, numcomps),
            offset_of!(Jp2, color_space), offset_of!(Jp2, comps), offset_of!(Jp2, icc_profile_buf),
            offset_of!(Jp2, icc_profile_len),
        ],
        "OpenJPEG"
    );
    use openjpeg::{Band, Chunk, CodeBlock, Limits, Needs, Segment, TileComponent, TileCounts};
    // (After them what OpenJPEG's own structs take, for the memory plan.)
    assert_eq!(
        layout(openjpeg::dfv_opj_layout)[..14],
        [
            size_of::<TileComponent>(), offset_of!(TileComponent, bands), size_of::<Band>(), offset_of!(Band, step),
            size_of::<CodeBlock>(), offset_of!(CodeBlock, segments), size_of::<Segment>(), size_of::<Chunk>(),
            size_of::<TileCounts>(), offset_of!(TileCounts, chunks), size_of::<Needs>(), offset_of!(Needs, steps),
            size_of::<Limits>(), offset_of!(Limits, segments),
        ],
        "shim/opj_shim.c"
    );
}

// ---- each library at work ---------------------------------------------------------------------

/// `px` (planes: G, B, R, as an identity matrix wants them) as one AV1 4:4:4 picture of 8 bits. `quality` None: lossless.
fn av1_encode(px: &[u8], w: usize, h: usize, quality: Option<c_int>) -> Vec<u8> {
    // SAFETY: the calls in the order aom_encoder.h gives; every status checked.
    unsafe {
        let iface = aom::aom_codec_av1_cx();
        let mut cfg: aom::EncoderConfig = zeroed();
        assert_eq!(aom::aom_codec_enc_config_default(iface, &mut cfg, aom::USAGE_ALL_INTRA), 0);
        (cfg.g_w, cfg.g_h, cfg.g_threads) = (w as u32, h as u32, 2);
        (cfg.g_profile, cfg.g_limit, cfg.g_lag_in_frames, cfg.rc_end_usage) = (1, 1, 0, aom::RC_Q);
        let mut enc: aom::Codec = zeroed();
        assert_eq!(aom::aom_codec_enc_init_ver(&mut enc, iface, &cfg, 0, aom::ENCODER_ABI), 0);
        assert_eq!(aom::aom_codec_control(&mut enc, aom::SET_CPUUSED, 6 as c_int), 0);
        match quality {
            Some(q) => assert_eq!(aom::aom_codec_control(&mut enc, aom::SET_CQ_LEVEL, q), 0),
            None => assert_eq!(aom::aom_codec_control(&mut enc, aom::SET_LOSSLESS, 1 as c_int), 0),
        }
        let img = aom::aom_img_alloc(null_mut(), aom::FMT_I444, w as u32, h as u32, 32);
        assert!(!img.is_null());
        for (plane, channel) in [1, 2, 0].into_iter().enumerate() {
            for y in 0..h {
                let row = (*img).planes[plane].add(y * (*img).stride[plane] as usize);
                for x in 0..w {
                    *row.add(x) = px[(y * w + x) * 3 + channel];
                }
            }
        }
        let mut out = Vec::new();
        assert_eq!(aom::aom_codec_encode(&mut enc, img, 0, 1, 0), 0);
        loop {
            let mut iter = null();
            let mut any = false;
            while let Some(p) = aom::aom_codec_get_cx_data(&mut enc, &mut iter).as_ref() {
                if p.kind == aom::PACKET_FRAME {
                    out.extend_from_slice(std::slice::from_raw_parts(p.frame.buf as *const u8, p.frame.sz));
                    any = true;
                }
            }
            if !any && !out.is_empty() {
                break;
            }
            assert_eq!(aom::aom_codec_encode(&mut enc, null(), 0, 1, 0), 0);
        }
        aom::aom_img_free(img);
        assert_eq!(aom::aom_codec_destroy(&mut enc), 0);
        out
    }
}

/// The first picture of an AV1 stream as RGB again (its planes are G, B, R), and the level its transforms ran at.
fn av1_decode(stream: &[u8]) -> Result<(usize, usize, Vec<u8>, c_int), c_int> {
    // SAFETY: the calls in the order dav1d.h gives; every status checked;
    // the planes are read within the size and stride the picture states.
    unsafe {
        let mut s: dav1d::Settings = zeroed();
        dav1d::dav1d_default_settings(&mut s);
        (s.n_threads, s.max_frame_delay) = (4, 1);
        let mut c = null_mut();
        assert_eq!(dav1d::dav1d_open(&mut c, &s), 0);
        let mut data: dav1d::Data = zeroed();
        let room = dav1d::dav1d_data_create(&mut data, stream.len());
        assert!(!room.is_null());
        std::ptr::copy_nonoverlapping(stream.as_ptr(), room, stream.len());
        let mut status = dav1d::dav1d_send_data(c, &mut data);
        let mut p: dav1d::Picture = zeroed();
        if status == 0 {
            status = dav1d::dav1d_get_picture(c, &mut p);
        }
        dav1d::dav1d_data_unref(&mut data);
        let got = if status == 0 {
            assert_eq!((p.p.layout, p.p.bpc), (dav1d::LAYOUT_I444, 8));
            let (w, h) = (p.p.w as usize, p.p.h as usize);
            let mut px = vec![0u8; w * h * 3];
            for (plane, channel) in [1, 2, 0].into_iter().enumerate() {
                for y in 0..h {
                    let row = (p.data[plane] as *const u8).offset(y as isize * p.stride[(plane > 0) as usize]);
                    for x in 0..w {
                        px[(y * w + x) * 3 + channel] = *row.add(x);
                    }
                }
            }
            Ok((w, h, px, dfv_probe_dav1d_level(c)))
        } else {
            Err(status)
        };
        dav1d::dav1d_picture_unref(&mut p);
        dav1d::dav1d_close(&mut c);
        assert!(c.is_null());
        got
    }
}

#[test]
fn libaom_writes_and_dav1d_reads_av1() {
    let stream = av1_encode(&picture(), W, H, None);
    let (w, h, px, _) = av1_decode(&stream).expect("dav1d reads libaom's picture");
    assert_eq!((w, h), (W, H));
    assert!(px == picture(), "a lossless picture comes back exactly");
    // Damaged: an error or another picture, never a crash.
    for cut in [0usize, 5, stream.len() / 2] {
        let mut bad = stream.clone();
        if cut == 0 {
            bad.truncate(stream.len() / 3);
        } else {
            bad[cut] ^= 0x5a;
        }
        let _ = av1_decode(&bad);
    }
    assert!(av1_decode(&stream[..stream.len() / 3]).is_err());
}

/// Set only in `clib_throws_child`: libjxl takes its memory from the probe.
static COUNTED: AtomicBool = AtomicBool::new(false);

/// What a coder is made with: null for libjxl's own memory, or the probe's.
fn memory<T>() -> *const T {
    /// `JxlMemoryManager`.
    #[repr(C)]
    struct Memory {
        user: usize,
        alloc: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
        free: unsafe extern "C" fn(*mut c_void, *mut c_void),
    }
    static PROBE: Memory = Memory { user: 0, alloc: dfv_probe_take, free: dfv_probe_give };
    if COUNTED.load(Ordering::SeqCst) {
        (&raw const PROBE).cast()
    } else {
        null()
    }
}

/// `px` as a JPEG XL file in `out`: its size, or the call that failed.
/// `distance` None: lossless. The efforts are DFV's own (PHASE5_DESIGN 5.3).
fn jxl_encode_into(px: &[u8], w: usize, h: usize, distance: Option<f32>, runner: Option<&jxl::Runner>, out: &mut [u8]) -> Result<usize, &'static str> {
    // SAFETY: the calls in the order encode.h gives, up to the first that
    // fails; the encoder goes before `runner`.
    unsafe {
        let enc = jxl::JxlEncoderCreate(memory());
        if enc.is_null() {
            return Err("JxlEncoderCreate");
        }
        let mut work = || {
            let ok = |status: c_int, call: &'static str| if status == jxl::ENC_SUCCESS { Ok(()) } else { Err(call) };
            if let Some(r) = runner {
                ok(jxl::JxlEncoderSetParallelRunner(enc, r), "JxlEncoderSetParallelRunner")?;
            }
            let mut info: jxl::BasicInfo = zeroed();
            jxl::JxlEncoderInitBasicInfo(&mut info);
            (info.xsize, info.ysize, info.bits_per_sample) = (w as u32, h as u32, 8);
            info.uses_original_profile = distance.is_none() as c_int;
            ok(jxl::JxlEncoderSetBasicInfo(enc, &info), "JxlEncoderSetBasicInfo")?;
            let mut srgb: jxl::ColorEncoding = zeroed();
            jxl::JxlColorEncodingSetToSRGB(&mut srgb, 0);
            ok(jxl::JxlEncoderSetColorEncoding(enc, &srgb), "JxlEncoderSetColorEncoding")?;
            let frame = jxl::JxlEncoderFrameSettingsCreate(enc, null());
            if frame.is_null() {
                return Err("JxlEncoderFrameSettingsCreate");
            }
            let effort = if distance.is_some() { 5 } else { 3 };
            ok(jxl::JxlEncoderFrameSettingsSetOption(frame, jxl::FRAME_SETTING_EFFORT, effort), "JxlEncoderFrameSettingsSetOption")?;
            match distance {
                Some(d) => ok(jxl::JxlEncoderSetFrameDistance(frame, d), "JxlEncoderSetFrameDistance")?,
                None => ok(jxl::JxlEncoderSetFrameLossless(frame, 1), "JxlEncoderSetFrameLossless")?,
            }
            let format = jxl::PixelFormat { num_channels: 3, data_type: jxl::TYPE_UINT8, endianness: 0, align: 0 };
            ok(jxl::JxlEncoderAddImageFrame(frame, &format, px.as_ptr().cast(), px.len()), "JxlEncoderAddImageFrame")?;
            jxl::JxlEncoderCloseInput(enc);
            let (mut next, mut left) = (out.as_mut_ptr(), out.len());
            ok(jxl::JxlEncoderProcessOutput(enc, &mut next, &mut left), "JxlEncoderProcessOutput")?;
            Ok(out.len() - left)
        };
        let done = work();
        jxl::JxlEncoderDestroy(enc);
        done
    }
}

fn jxl_encode(px: &[u8], w: usize, h: usize, distance: Option<f32>) -> Vec<u8> {
    let mut out = vec![0u8; px.len() + 4096];
    let n = jxl_encode_into(px, w, h, distance, None, &mut out).unwrap();
    out.truncate(n);
    out
}

/// The picture in `px` (made as long as it is), or the status that ended the decoding; -1 for a call before it.
fn jxl_decode_into(file: &[u8], runner: Option<&jxl::Runner>, px: &mut Vec<u8>) -> Result<(usize, usize), c_int> {
    // SAFETY: the calls in the order decode.h gives, up to the first that
    // fails; the buffer has the size of the picture the header states; the
    // decoder goes before `runner`.
    unsafe {
        let dec = jxl::JxlDecoderCreate(memory());
        if dec.is_null() {
            return Err(-1);
        }
        let mut work = || {
            let ok = |status: c_int| if status == jxl::DEC_SUCCESS { Ok(()) } else { Err(-1) };
            if let Some(r) = runner {
                ok(jxl::JxlDecoderSetParallelRunner(dec, r))?;
            }
            ok(jxl::JxlDecoderSubscribeEvents(dec, jxl::DEC_BASIC_INFO | jxl::DEC_FULL_IMAGE))?;
            ok(jxl::JxlDecoderSetInput(dec, file.as_ptr(), file.len()))?;
            jxl::JxlDecoderCloseInput(dec);
            let format = jxl::PixelFormat { num_channels: 3, data_type: jxl::TYPE_UINT8, endianness: 0, align: 0 };
            let (mut w, mut h) = (0, 0);
            loop {
                match jxl::JxlDecoderProcessInput(dec) {
                    jxl::DEC_BASIC_INFO => {
                        let mut info: jxl::BasicInfo = zeroed();
                        ok(jxl::JxlDecoderGetBasicInfo(dec, &mut info))?;
                        (w, h) = (info.xsize as usize, info.ysize as usize);
                        if w * h > 1 << 24 {
                            return Err(-1); // a damaged size
                        }
                        px.resize(w * h * 3, 0);
                    }
                    jxl::DEC_NEED_IMAGE_OUT_BUFFER => ok(jxl::JxlDecoderSetImageOutBuffer(dec, &format, px.as_mut_ptr().cast(), px.len()))?,
                    jxl::DEC_FULL_IMAGE => {}
                    jxl::DEC_SUCCESS => return Ok((w, h)),
                    other => return Err(other),
                }
            }
        };
        let done = work();
        jxl::JxlDecoderDestroy(dec);
        done
    }
}

fn jxl_decode(file: &[u8]) -> Result<(usize, usize, Vec<u8>), c_int> {
    let mut px = Vec::new();
    jxl_decode_into(file, None, &mut px).map(|(w, h)| (w, h, px))
}

#[test]
fn libjxl_writes_and_reads_jpeg_xl() {
    let file = jxl_encode(&picture(), W, H, None);
    let (w, h, px) = jxl_decode(&file).expect("libjxl reads its own file");
    assert_eq!((w, h), (W, H));
    assert!(px == picture(), "a lossless picture comes back exactly");
    assert!(jxl_decode(&file[..file.len() / 2]).is_err());
    let lossy = jxl_encode(&busy(96, 80), 96, 80, Some(1.0));
    for at in (12..lossy.len()).step_by(37) {
        let mut bad = lossy.clone();
        bad[at] ^= 0xff;
        let _ = jxl_decode(&bad); // an error or another picture, never a crash
    }
}

const POOL_TASKS: usize = 4;

/// A `JxlParallelRunner` on the decode pool, `POOL_TASKS` values at a time.
unsafe extern "C" fn on_the_pool(_: *mut c_void, opaque: *mut c_void, init: jxl::RunInit, run: jxl::RunFunction, start: u32, end: u32) -> c_int {
    // SAFETY: as parallel_runner.h asks: `init` once, then every value once,
    // each task with its own thread number, all done when this returns.
    unsafe {
        let status = init(opaque, POOL_TASKS);
        if status != 0 {
            return status;
        }
        let (next, opaque) = (AtomicU32::new(start), opaque as usize);
        dfv_core::api::pool_for(POOL_TASKS).in_place_scope(|s| {
            for thread in 0..POOL_TASKS {
                let next = &next;
                s.spawn(move |_| loop {
                    let value = next.fetch_add(1, Ordering::SeqCst);
                    if value >= end {
                        break;
                    }
                    run(opaque as *mut c_void, value, thread);
                });
            }
        });
    }
    0
}

const POOL: jxl::Runner = jxl::Runner { run: on_the_pool, user: null_mut() };

/// What libjxl's own work throws on a pool thread, inside Rust's frames,
/// becomes an error of the step, and the pool goes on.
#[test]
fn an_exception_in_libjxls_work_does_not_reach_the_pool() {
    let caught = || {
        // SAFETY: reads a counter.
        unsafe { jxl::dfv_jxl_caught() }
    };
    for round in 0..50 {
        for at in [-1, 0, 5, 63, 64] {
            let (before, mut done) = (caught(), -1);
            // SAFETY: the runner is a constant; `done` a live number.
            let got = unsafe { dfv_probe_jxl_throws(&POOL, at, &mut done) };
            if at == 64 {
                assert_eq!((got, done), (0, 64), "round {round}: nothing thrown");
            } else {
                assert_eq!(got, -1, "round {round}: thrown at {at}");
                assert!((0..64).contains(&done) && caught() > before, "round {round}: thrown at {at}, {done} done");
            }
        }
    }
    let px = busy(700, 500);
    let mut out = vec![0u8; px.len()];
    let n = jxl_encode_into(&px, 700, 500, None, Some(&POOL), &mut out).unwrap();
    assert!(out[..n] == jxl_encode(&px, 700, 500, None), "the same file from four tasks and from one thread");
    let mut back = Vec::new();
    assert_eq!(jxl_decode_into(&out[..n], Some(&POOL), &mut back), Ok((700, 500)));
    assert!(back == px);
}

fn webp_encode(rgba: &[u8], w: usize, h: usize) -> Vec<u8> {
    assert_eq!(rgba.len(), w * h * 4);
    let mut out = null_mut();
    // SAFETY: the picture has w * h * 4 bytes; the output is the library's until freed.
    unsafe {
        let n = webp::WebPEncodeLosslessRGBA(rgba.as_ptr(), w as c_int, h as c_int, w as c_int * 4, &mut out);
        assert!(n > 0 && !out.is_null());
        let file = std::slice::from_raw_parts(out, n).to_vec();
        webp::WebPFree(out.cast::<c_void>());
        file
    }
}

fn with_alpha(px: &[u8]) -> Vec<u8> {
    px.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect()
}

#[test]
fn libwebp_writes_webp() {
    let file = webp_encode(&with_alpha(&picture()), W, H);
    let mut dec = image_webp::WebPDecoder::new(std::io::Cursor::new(file)).unwrap();
    assert_eq!(dec.dimensions(), (W as u32, H as u32));
    let mut px = vec![0u8; dec.output_buffer_size().unwrap()];
    dec.read_image(&mut px).unwrap();
    let want = if dec.has_alpha() { with_alpha(&picture()) } else { picture() };
    assert!(px == want, "a lossless picture comes back exactly");
}

/// Memory as an OpenJPEG stream.
struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

unsafe extern "C" fn read(buffer: *mut c_void, len: usize, user: *mut c_void) -> usize {
    // SAFETY: `user` is the Reader given to the stream, `buffer` has `len` bytes.
    unsafe {
        let r = &mut *(user as *mut Reader);
        let n = len.min(r.data.len() - r.at);
        if n == 0 {
            return usize::MAX;
        }
        std::ptr::copy_nonoverlapping(r.data[r.at..].as_ptr(), buffer.cast(), n);
        r.at += n;
        n
    }
}

unsafe extern "C" fn skip(len: i64, user: *mut c_void) -> i64 {
    // SAFETY: as in `read`.
    let r = unsafe { &mut *(user as *mut Reader) };
    let to = (r.at as i64).saturating_add(len).clamp(0, r.data.len() as i64) as usize;
    let moved = to as i64 - r.at as i64;
    r.at = to;
    if moved == 0 && len != 0 {
        -1
    } else {
        moved
    }
}

unsafe extern "C" fn seek(pos: i64, user: *mut c_void) -> c_int {
    // SAFETY: as in `read`.
    let r = unsafe { &mut *(user as *mut Reader) };
    if (0..=r.data.len() as i64).contains(&pos) {
        r.at = pos as usize;
        1
    } else {
        0
    }
}

fn j2k_decode(file: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    let mut reader = Reader { data: file, at: 0 };
    // SAFETY: the calls in the order openjpeg.h gives; `reader` outlives the
    // stream; each channel has w * h samples.
    unsafe {
        let stream = openjpeg::opj_stream_default_create(1);
        assert!(!stream.is_null());
        openjpeg::opj_stream_set_read_function(stream, Some(read));
        openjpeg::opj_stream_set_skip_function(stream, Some(skip));
        openjpeg::opj_stream_set_seek_function(stream, Some(seek));
        openjpeg::opj_stream_set_user_data(stream, (&mut reader as *mut Reader).cast(), None);
        openjpeg::opj_stream_set_user_data_length(stream, file.len() as u64);
        let codec = openjpeg::opj_create_decompress(openjpeg::CODEC_J2K);
        let mut p: Box<openjpeg::DecoderParameters> = Box::new(zeroed());
        openjpeg::opj_set_default_decoder_parameters(&mut *p);
        assert_eq!(openjpeg::opj_setup_decoder(codec, &mut *p), 1);
        let mut image = null_mut();
        let ok = openjpeg::opj_read_header(stream, codec, &mut image) == 1
            && openjpeg::opj_decode(codec, stream, image) == 1
            && openjpeg::opj_end_decompress(codec, stream) == 1;
        let got = ok.then(|| {
            let image = &*image;
            let comps = std::slice::from_raw_parts(image.comps, image.numcomps as usize);
            let (w, h) = (comps[0].w as usize, comps[0].h as usize);
            assert!(comps.len() == 3 && comps.iter().all(|c| c.prec == 8 && c.sgnd == 0 && !c.data.is_null()));
            let px = (0..w * h).flat_map(|i| comps.iter().map(move |c| *c.data.add(i) as u8)).collect();
            (w, h, px)
        });
        if !image.is_null() {
            openjpeg::opj_image_destroy(image);
        }
        openjpeg::opj_destroy_codec(codec);
        openjpeg::opj_stream_destroy(stream);
        got
    }
}

#[test]
fn openjpeg_reads_jpeg_2000() {
    let file = include_bytes!("clib/small.j2k");
    let (w, h, px) = j2k_decode(file).expect("OpenJPEG reads Pillow's file");
    assert_eq!((w, h), (W, H));
    assert!(px == picture(), "a lossless picture comes back exactly");
    assert!(j2k_decode(&file[..40]).is_none());
}

fn xz_decode(file: &[u8], size: usize) -> Result<Vec<u8>, c_int> {
    let mut out = vec![0u8; size];
    let (mut limit, mut at, mut done) = (u64::MAX, 0, 0);
    // SAFETY: the buffers have the sizes given; a null allocator is malloc.
    let status = unsafe {
        lzma::lzma_stream_buffer_decode(&mut limit, 0, null(), file.as_ptr(), &mut at, file.len(), out.as_mut_ptr(), &mut done, size)
    };
    if status != lzma::OK {
        return Err(status);
    }
    out.truncate(done);
    Ok(out)
}

#[test]
fn liblzma_reads_xz() {
    let file = include_bytes!("clib/small.xz");
    assert!(xz_decode(file, W * H * 3).unwrap() == picture());
    assert_eq!(xz_decode(file, W * H * 3 - 1), Err(lzma::BUF_ERROR), "no room for the last byte");
    let mut bad = *file;
    bad[70] ^= 1;
    assert!(xz_decode(&bad, W * H * 3).is_err());
}

// The two libraries inside libjxl's, which it needs for compressed metadata
// and for colour spaces other than sRGB: neither is used above.
extern "C" {
    fn BrotliEncoderCompress(quality: c_int, lgwin: c_int, mode: c_int, n: usize, from: *const u8, len: *mut usize, to: *mut u8) -> c_int;
    fn BrotliDecoderDecompress(n: usize, from: *const u8, len: *mut usize, to: *mut u8) -> c_int;
    fn skcms_sRGB_profile() -> *const c_void;
    fn skcms_XYZD50_profile() -> *const c_void;
    fn skcms_Transform(
        from: *const c_void, format: c_int, alpha: c_int, profile: *const c_void,
        to: *mut c_void, to_format: c_int, to_alpha: c_int, to_profile: *const c_void, pixels: usize,
    ) -> bool;
}

#[test]
fn brotli_packs_and_unpacks() {
    let px = busy(96, 80);
    let (mut packed, mut n) = (vec![0u8; px.len() * 2], px.len() * 2);
    let (mut back, mut m) = (vec![0u8; px.len()], px.len());
    // SAFETY: each length is its buffer's; quality 5, a window of 2^22 bytes, any kind of data.
    unsafe {
        assert_eq!(BrotliEncoderCompress(5, 22, 0, px.len(), px.as_ptr(), &mut n, packed.as_mut_ptr()), 1);
        assert_eq!(BrotliDecoderDecompress(n, packed.as_ptr(), &mut m, back.as_mut_ptr()), 1);
        assert!(n < px.len() && m == px.len() && back == px);
        assert_ne!(BrotliDecoderDecompress(n / 2, packed.as_ptr(), &mut m, back.as_mut_ptr()), 1, "half of it");
    }
}

#[test]
fn skcms_changes_colours_and_back() {
    const RGB_888: c_int = 10;
    const RGB_FFF: c_int = 34;
    let mut px = picture();
    px[..3].fill(255);
    let mut xyz = vec![0f32; px.len()];
    let mut back = vec![0u8; px.len()];
    // SAFETY: three samples a pixel on both sides, in buffers of that size; the profiles are constants.
    unsafe {
        let (srgb, d50) = (skcms_sRGB_profile(), skcms_XYZD50_profile());
        assert!(skcms_Transform(px.as_ptr().cast(), RGB_888, 0, srgb, xyz.as_mut_ptr().cast(), RGB_FFF, 0, d50, W * H));
        assert!(skcms_Transform(xyz.as_ptr().cast(), RGB_FFF, 0, d50, back.as_mut_ptr().cast(), RGB_888, 0, srgb, W * H));
    }
    // White is D50's own colour there.
    assert!(xyz[..3].iter().zip([0.9642, 1.0, 0.8249]).all(|(a, b)| (a - b).abs() < 0.001), "{:?}", &xyz[..3]);
    assert!(px.iter().zip(&back).all(|(a, b)| a.abs_diff(*b) <= 1));
}

/// libjpeg-turbo comes with turbojpeg-sys, not from `sources.toml`.
#[test]
fn libjpeg_turbo_writes_and_reads_jpeg() {
    use dfv_engine::jpeg::turbo::{Layout, Turbo};
    use turbojpeg_sys as tj;
    extern "C" {
        // As turbo.rs says: the crate's own declarations have the wrong size_t on Windows.
        fn tj3Compress8(handle: *mut c_void, from: *const u8, w: c_int, pitch: c_int, h: c_int, format: c_int, to: *mut *mut u8, size: *mut usize) -> c_int;
    }
    let write = |px: &[u8], w: usize, h: usize, settings: &[(tj::TJPARAM, c_int)]| {
        // SAFETY: a compressor of its own, `h` rows of `w` pixels, and the buffer TurboJPEG makes, copied and freed.
        unsafe {
            let handle = tj::tj3Init(tj::TJINIT_TJINIT_COMPRESS as c_int);
            assert!(!handle.is_null());
            for &(name, value) in settings {
                assert_eq!(tj::tj3Set(handle, name as c_int, value), 0);
            }
            let (mut out, mut size) = (null_mut(), 0usize);
            let rc = tj3Compress8(handle, px.as_ptr(), w as c_int, 0, h as c_int, tj::TJPF_TJPF_RGB as c_int, &mut out, &mut size);
            assert_eq!(rc, 0, "{}", text(tj::tj3GetErrorStr(handle)));
            let file = std::slice::from_raw_parts(out, size).to_vec();
            tj::tj3Free(out.cast());
            tj::tj3Destroy(handle);
            file
        }
    };
    let (w, h) = (197, 130);
    let px = busy(w, h);
    let read = |file: &[u8]| {
        let mut out = vec![0u8; px.len()];
        let mut turbo = Turbo::new().unwrap();
        let facts = turbo.header(file).unwrap();
        assert_eq!((facts.width, facts.height), (w as u32, h as u32));
        turbo.decode8(file, &mut out, w * 3, Layout::Rgb).map(|warned| (facts.lossless, warned, out))
    };
    let (lossless, warned, out) = read(&write(&px, w, h, &[(tj::TJPARAM_TJPARAM_LOSSLESS, 1)])).unwrap();
    assert!(lossless && warned.is_none() && out == px, "a lossless picture comes back exactly");
    let file = write(&px, w, h, &[(tj::TJPARAM_TJPARAM_QUALITY, 100), (tj::TJPARAM_TJPARAM_SUBSAMP, tj::TJSAMP_TJSAMP_444 as c_int)]);
    let (lossless, warned, out) = read(&file).unwrap();
    let far = px.iter().zip(&out).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    println!("libjpeg-turbo at quality 100: at most {far} levels away");
    assert!(!lossless && warned.is_none() && far <= 4);
    assert!(!matches!(read(&file[..file.len() / 2]), Ok((_, None, _))), "half a file is not read as a whole one");
}

// ---- without memory ---------------------------------------------------------------------------

#[link(name = "dfv_probe_new", kind = "static", modifiers = "-bundle")]
extern "C" {
    fn dfv_probe_take(_: *mut c_void, size: usize) -> *mut c_void;
    fn dfv_probe_give(_: *mut c_void, block: *mut c_void);
    fn dfv_probe_grant(n: i64) -> i64;
    fn dfv_probe_held() -> i64;
}
extern "C" {
    // (In the shim that ships, for this test alone.)
    fn dfv_jxl_test_memory(take: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void, give: unsafe extern "C" fn(*mut c_void, *mut c_void));
}
const THROWS: &str = "DFV_TEST_CLIB_THROWS";

/// Run only as the child of `what_libjxl_throws_becomes_an_error_and_its_memory_comes_back`.
#[test]
fn clib_throws_child() {
    if std::env::var_os(THROWS).is_none() {
        return;
    }
    COUNTED.store(true, Ordering::SeqCst);
    // SAFETY: both take what malloc gave, whoever asked it.
    unsafe { dfv_jxl_test_memory(dfv_probe_take, dfv_probe_give) };
    const ALL: i64 = i64::MAX;
    // SAFETY: these read or set a counter each.
    let caught = || unsafe { jxl::dfv_jxl_caught() };
    let held = || unsafe { dfv_probe_held() };
    // libjxl loses up to 9 small blocks by itself, where a constructor
    // throws; one of the picture's planes would be 720 KB.
    const SMALL: i64 = 16 << 10;
    // Grant `n` more requests; how many were asked for since `ALL` were granted.
    let grant = |n| ALL - unsafe { dfv_probe_grant(n) };
    // More than one group of 256 x 256, so that the pool has something to do.
    let (w, h) = (600, 300);
    let px = busy(w, h);
    let (mut out, mut back) = (vec![0u8; 2 * px.len()], vec![0u8; px.len()]);
    let n = jxl_encode_into(&px, w, h, Some(1.0), None, &mut out).unwrap();
    let file = out[..n].to_vec();
    // How it is written; None: `file` is read.
    let (lossy, lossless) = (Some(Some(1.0)), Some(None));
    for (name, writes, runner) in [
        ("reading, one thread", None, None),
        ("reading, on the pool", None, Some(&POOL)),
        ("writing, one thread", lossy, None),
        ("writing, on the pool", lossy, Some(&POOL)),
        ("writing without loss, one thread", lossless, None),
        ("writing without loss, on the pool", lossless, Some(&POOL)),
    ] {
        let mut work = || match writes {
            Some(distance) => jxl_encode_into(&px, w, h, distance, runner, &mut out).is_ok(),
            None => jxl_decode_into(&file, runner, &mut back).is_ok(),
        };
        // (Once for what is made only once and stays.)
        assert!(work(), "{name}");
        let stays = held();
        grant(ALL);
        assert!(work(), "{name}");
        let asked = grant(ALL);
        assert!(held() - stays < SMALL, "{name}: {} bytes left behind by a good run", held() - stays);
        let (mut tries, mut errors, mut thrown, mut most) = (0, 0, 0, 0);
        for n in (0..asked).step_by(asked as usize / 50 + 1) {
            let (start, before) = (held(), caught());
            grant(n);
            let ok = work();
            grant(ALL);
            // (On the pool a run asks for fewer when fewer threads take part.)
            assert!(!ok || n > asked * 3 / 4, "{name}: well with only {n} of {asked} requests granted");
            tries += 1;
            errors += !ok as i32;
            thrown += (caught() > before) as i32;
            most = most.max(held() - start);
        }
        println!("{name}: {asked} requests; refused from one of {tries} on: {errors} errors, {thrown} by exceptions, at most {most} bytes lost");
        assert!(thrown > tries / 2, "{name}: this test no longer tries what it is for");
        assert!(most < SMALL, "{name}: {most} bytes lost after a refusal");
        assert!(work(), "{name}: not well again");
    }
    println!("child ok");
}

/// The same on every system (macOS has no limit for a process that its malloc
/// keeps to, as the next test needs): libjxl's own code throws, on the calling
/// thread and on the pool, the shim answers with an error, and what was taken
/// on the way is given back.
#[test]
fn what_libjxl_throws_becomes_an_error_and_its_memory_comes_back() {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "clib_throws_child", "--nocapture", "--test-threads=1"])
        .env(THROWS, "1")
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    println!("{text}");
    assert!(out.status.success() && text.contains("child ok"), "the child failed ({}):\n{text}", out.status);
}

// Not on macOS: it has no limit for a process that its malloc keeps to.
#[cfg(not(target_os = "macos"))]
const LOW: &str = "DFV_TEST_CLIB_LOW_MEMORY";

/// Grow this thread's stack by 1 MB. Windows commits a stack page by page as
/// it is used, and ends the process when it can't: any code's fate on any
/// thread, and not what this test is about.
#[cfg(not(target_os = "macos"))]
#[inline(never)]
fn grow_stack() {
    let mut room = [0u8; 1 << 20];
    for page in room.chunks_mut(4096) {
        // SAFETY: a byte of a live array.
        unsafe { std::ptr::write_volatile(&mut page[0], 1) };
    }
    std::hint::black_box(&room);
}

/// Run only as the child of `memory_that_runs_out_in_libjxl_is_an_error_not_an_abort`:
/// the same picture written and read again and again, each time with a
/// little more memory to spare (as many KB as `LOW` says), until it goes well
/// three times running.
#[cfg(not(target_os = "macos"))]
#[test]
fn clib_low_memory_child() {
    let Some(step) = std::env::var(LOW).ok().map(|kb| kb.parse::<u64>().unwrap() << 10) else {
        return;
    };
    dfv_engine::sys::guard();
    const MB: u64 = 1 << 20;
    let (w, h) = (1000, 700);
    let px = busy(w, h);
    let mut out = vec![0u8; px.len()];
    let mut back = vec![0u8; px.len()];
    // The pool's threads that `POOL` uses, each held until all are there. (On one processor
    // the pool has fewer: four never came, and the test waited for good.)
    let threads = POOL_TASKS.min(dfv_core::api::pool_threads());
    let all = std::sync::Barrier::new(threads);
    dfv_core::api::pool_for(threads).in_place_scope(|s| {
        for _ in 0..threads {
            s.spawn(|_| {
                all.wait();
                grow_stack();
            });
        }
    });
    grow_stack();
    // Once each with all the memory there is, which also makes the file to read.
    let n = jxl_encode_into(&px, w, h, Some(1.0), Some(&POOL), &mut out).unwrap();
    let file = out[..n].to_vec();
    jxl_decode_into(&file, Some(&POOL), &mut back).unwrap();
    // SAFETY: reads a counter.
    let caught = || unsafe { jxl::dfv_jxl_caught() };
    let job = job::Job::of_this_process();
    let mut thrown = 0;
    // How it is written; None: `file` is read.
    let (lossy, lossless) = (Some(Some(1.0)), Some(None));
    // (Reading first: it needs 10 MB, and the heap may keep 17 after writing.)
    for (name, writes, runner) in [
        ("reading, one thread", None, None),
        ("reading, on the pool", None, Some(&POOL)),
        ("writing, one thread", lossy, None),
        ("writing, on the pool", lossy, Some(&POOL)),
        ("writing without loss, on the pool", lossless, Some(&POOL)),
    ] {
        let (start, held, before) = (job::committed(), job::held(), caught());
        let (mut spare, mut errors, mut good, mut written) = (0, 0, 0, 0);
        while good < 3 {
            assert!(spare < 400 * MB, "{name}: still an error with {} MB to spare", spare / MB);
            job.set(Some(start + spare));
            let ok = match writes {
                Some(distance) => jxl_encode_into(&px, w, h, distance, runner, &mut out).inspect(|&n| written = n).is_ok(),
                None => jxl_decode_into(&file, runner, &mut back).is_ok(),
            };
            (errors, good) = if ok { (errors, good + 1) } else { (errors + 1, 0) };
            spare += step;
        }
        job.set(None);
        let left = job::held().saturating_sub(held);
        let threw = caught() - before;
        println!("{name}: {errors} errors, {threw} of them exceptions, then well with {} MB to spare; {} KB left behind", spare / MB, left >> 10);
        assert!(errors > 3, "{name}: the limit did not hold");
        // The heap keeps up to 17 MB by itself, however many errors there were
        // (90 or 1,300); a plane of floats lost at each error in writing
        // would be over 120.
        assert!(left < 40 * MB, "{name}: {} MB left behind", left / MB);
        if writes == lossy {
            assert!(out[..written] == file[..], "{name}: another file after the errors");
        }
        thrown += threw;
    }
    assert!(thrown > 0, "nothing was thrown: this test no longer tries what it is for");
    println!("child ok");
}

/// libjxl throws std::bad_alloc through its C functions; before the shim
/// (`third_party/shim/jxl_shim.cc`) that ended the process.
#[cfg(not(target_os = "macos"))]
#[test]
fn memory_that_runs_out_in_libjxl_is_an_error_not_an_abort() {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "clib_low_memory_child", "--nocapture", "--test-threads=1"])
        .env(LOW, "1024")
        // glibc reserves 64 MB for each thread's small blocks and keeps large
        // ones for the next time: no limit would be felt.
        .env("GLIBC_TUNABLES", "glibc.malloc.arena_max=1:glibc.malloc.mmap_threshold=131072")
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    println!("{text}");
    assert!(out.status.success() && text.contains("child ok"), "the child failed ({}):\n{text}", out.status);
}

// ---- the switches (3.4) -----------------------------------------------------------------------

extern "C" {
    // libwebp's lossless encoder: the pointer it calls, and the functions
    // that fill it in for each instruction set (its src/dsp/lossless_enc.c).
    #[link_name = "VP8LSubtractGreenFromBlueAndRed"]
    static mut WEBP_SUBTRACT_GREEN: *const c_void;
}
#[cfg(target_arch = "x86_64")]
extern "C" {
    fn VP8LEncDspInitSSE2();
    fn VP8LEncDspInitSSE41();
    fn VP8LEncDspInitAVX2();
}
#[cfg(target_arch = "aarch64")]
extern "C" {
    fn VP8LEncDspInitNEON();
}

/// Which of libwebp's functions the last lossless picture was encoded with.
fn webp_level() -> c_int {
    #[cfg(target_arch = "x86_64")]
    let inits = [(1, VP8LEncDspInitSSE2 as unsafe extern "C" fn()), (2, VP8LEncDspInitSSE41), (3, VP8LEncDspInitAVX2)];
    #[cfg(target_arch = "aarch64")]
    let inits = [(5, VP8LEncDspInitNEON as unsafe extern "C" fn())];
    // SAFETY: the pointer is read on the one thread that encoded; each Init
    // only stores the addresses of its own functions, on any CPU, and the
    // next encode does not use them (this is the child's last use).
    unsafe {
        let used = std::ptr::read_volatile(&raw const WEBP_SUBTRACT_GREEN);
        let mut found = 0;
        for (level, init) in inits {
            init();
            if used == std::ptr::read_volatile(&raw const WEBP_SUBTRACT_GREEN) && found == 0 {
                found = level;
            }
        }
        found
    }
}

const CHILD: &str = "DFV_TEST_CLIB_CHILD";
const BUSY: (usize, usize) = (200, 160);

/// Run only as the child of `held_to_a_level_every_library_does_the_same_work`:
/// decodes the parent's files, encodes the same picture, then says which code
/// each library had chosen.
#[test]
fn clib_child() {
    let Some(dir) = std::env::var_os(CHILD).map(std::path::PathBuf::from) else {
        return;
    };
    dfv_engine::budget::apply_sim_cpu();
    let (w, h) = BUSY;
    let file = |name: &str| std::fs::read(dir.join(name)).unwrap();
    let (_, _, av1, dav1d_level) = av1_decode(&file("in.obu")).unwrap();
    let (_, _, jxl_px) = jxl_decode(&file("in.jxl")).unwrap();
    // SAFETY: reads highway's state.
    let dec_level = unsafe { dfv_probe_hwy_level() };
    let px = busy(w, h);
    let obu = av1_encode(&px, w, h, Some(20));
    // SAFETY: reads one pointer.
    let aom_level = unsafe { dfv_probe_aom_level() };
    let jxl_lossless = jxl_decode(&jxl_encode(&px, w, h, None)).unwrap().2;
    // SAFETY: as above.
    let enc_level = unsafe { dfv_probe_hwy_level() };
    let webp = webp_encode(&with_alpha(&px), w, h);
    println!("levels dav1d {dav1d_level} hwy {dec_level} {enc_level} aom {aom_level} webp {}", webp_level());
    let own = std::env::var("DFV_SIM_CPU").unwrap_or_default();
    for (name, data) in [("av1", &av1), ("jxl", &jxl_px), ("obu", &obu), ("jxl_lossless", &jxl_lossless), ("webp", &webp)] {
        std::fs::write(dir.join(format!("{name}.{own}")), data).unwrap();
    }
    println!("child ok");
}

/// The numbers after each name in the child's "levels" line.
fn child(dir: &std::path::Path, cpu: &str) -> Vec<i32> {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "clib_child", "--nocapture", "--test-threads=1"])
        .env(CHILD, dir)
        .env("DFV_SIM_CPU", cpu)
        .env_remove("AOM_SIMD_CAPS_MASK")
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && text.contains("child ok"), "DFV_SIM_CPU={cpu}: the child failed:\n{text}");
    let line = text.lines().find_map(|l| l.split_once("levels ")).unwrap().1;
    println!("DFV_SIM_CPU={cpu:?}: {line}");
    line.split_whitespace().filter_map(|w| w.parse().ok()).collect()
}

/// A folder with the files the children read.
fn for_the_children() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("dfv-clib-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (w, h) = BUSY;
    let px = busy(w, h);
    std::fs::write(dir.join("in.obu"), av1_encode(&px, w, h, Some(20))).unwrap();
    std::fs::write(dir.join("in.jxl"), jxl_encode(&px, w, h, Some(1.0))).unwrap();
    dir
}

/// `DFV_SIM_CPU` names x86's instruction sets: on Arm it changes nothing, and
/// each library uses NEON (5; highway, for libjxl, also SVE: 6). On Windows on
/// Arm highway is built with NEON as its only target, chooses nothing when it
/// runs and so tells 0, which its probe has for that: levels 1 and 2 here.
#[cfg(target_arch = "aarch64")]
#[test]
fn every_library_uses_neon_whatever_is_held() {
    let dir = for_the_children();
    let free = child(&dir, "");
    let held = child(&dir, "sse2");
    let fixed = |i: usize| cfg!(windows) && (i == 1 || i == 2);
    let neon = free.iter().enumerate().all(|(i, &l)| l >= 5 || fixed(i) && l == 0);
    assert!(free == held && free.len() == 5 && neon, "{free:?} {held:?}");
    for name in ["av1", "obu", "jxl", "jxl_lossless", "webp"] {
        let read = |cpu: &str| std::fs::read(dir.join(format!("{name}.{cpu}"))).unwrap();
        assert!(read("") == read("sse2"), "{name} differs");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn held_to_a_level_every_library_does_the_same_work() {
    let dir = for_the_children();
    // Levels: 1 SSE2 (or plain C), 2 SSE4.1, 3 AVX2, 4 AVX-512, of dav1d,
    // libjxl reading, libjxl writing, libaom and libwebp.
    let avx2 = is_x86_feature_detected!("avx2");
    let free = child(&dir, "");
    if avx2 {
        // Without the hold they do use AVX2 or better: the checks below mean something.
        assert!(free.iter().all(|&l| l >= 3), "{free:?}");
        assert_eq!(free[3..], [3, 3]);
    }
    let held = child(&dir, "avx2");
    if avx2 {
        // dav1d alone goes further by itself, on a CPU with AVX-512.
        assert_eq!(held, [3, 3, 3, 3, 3], "DFV_SIM_CPU=avx2 did not reach every library");
    }
    let sse41 = child(&dir, "sse41");
    // libaom's variance has no SSE4.1 version.
    assert_eq!(sse41, [2, 2, 2, 1, 2], "DFV_SIM_CPU=sse41 did not reach every library");
    let sse2 = child(&dir, "sse2");
    assert_eq!(sse2, [1, 1, 1, 1, 1], "DFV_SIM_CPU=sse2 did not reach every library");
    let read = |name: &str, cpu: &str| std::fs::read(dir.join(format!("{name}.{cpu}"))).unwrap();
    for cpu in ["avx2", "sse41", "sse2"] {
        for name in ["av1", "obu", "jxl_lossless", "webp"] {
            assert!(read(name, "") == read(name, cpu), "{name} differs at {cpu}");
        }
        // libjxl's lossy decoding is in floating point, rounded once less with FMA.
        let (a, b) = (read("jxl", ""), read("jxl", cpu));
        let far = a.iter().zip(&b).map(|(x, y)| x.abs_diff(*y)).max().unwrap();
        let differ = a.iter().zip(&b).filter(|(x, y)| x != y).count();
        println!("lossy JPEG XL at {cpu}: {differ} of {} samples differ, by at most {far}", a.len());
        assert!(a.len() == b.len() && far <= 1);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
