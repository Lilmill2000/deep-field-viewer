//! T17 (SPEED_PLAN 1.8): colour profiles (`src/colour/`) against the
//! Python app, on what `tests/fixtures/make.py` writes into `colour/`
//! (`make_colour_t17`).
//!
//! - Every profile (libvips' own Display P3 and sRGB, Windows' sRGB and SWOP
//!   CMYK, LittleCMS's sRGB, and hand-built Adobe RGB, P3, ProPhoto, linear,
//!   grey and near-sRGB ones, and every kind of table): the name,
//!   `profile_is_srgb` and `needs_srgb` for a colour and a grey picture
//!   exactly as Python, and the conversion within 2 levels of LittleCMS (the
//!   window) and of libvips (export and the preview) on 44,000 probe colours.
//! - About 3,600 broken and odd variants: where the engine answers, the
//!   answer is Python's (name, `needs_srgb`, and the conversion within 2 of
//!   LittleCMS); where it cannot be sure, it says needs_fallback.
//! - CMYK numbers with every kind of profile a CMYK picture may carry, as
//!   libvips brings them to sRGB (within 1 level: `fixture::INKS`), and
//!   whether it logs a line of the profile.
//! - Picture fixtures with profiles: the profile the engine reads from the
//!   file, and levels[0] converted as Python converts it.
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicI32;

use common::fixture::{self, INKS};
use common::{sha256, Json, Parser};
use dfv_engine::colour::cmyk::Inks;
use dfv_engine::colour::{self, ToSrgb};

/// SPEED_PLAN 1.8: within 2 levels of today's output.
const TOLERANCE: u8 = 2;

/// The fixture profiles LittleCMS opens but can't convert from: a table it
/// can't read, and none that a relative colorimetric transform can use.
const UNREADABLE: [&str; 2] = ["tab_unreadable", "tab_a2b2_only"];

fn dir() -> PathBuf {
    fixture::dir().join("colour")
}

fn expect() -> Json {
    let text = fs::read_to_string(dir().join("expect.json")).expect("colour/expect.json: run make.py");
    Parser::parse(&text)
}

fn read(name: &str) -> Vec<u8> {
    fs::read(dir().join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn map(j: &Json) -> &BTreeMap<String, Json> {
    match j {
        Json::Map(m) => m,
        _ => panic!("not a map"),
    }
}

fn flag(j: &Json, key: &str) -> bool {
    match j.at(key) {
        Json::Bool(b) => *b,
        other => panic!("{key}: {other:?}"),
    }
}

fn most(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
}

fn converted(t: &ToSrgb, input: &[u8]) -> Vec<u8> {
    let mut px = input.to_vec();
    t.convert(&mut px).unwrap();
    px
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

#[test]
fn every_profile_as_python() {
    let e = expect();
    let probe = read("probe.rgb");
    let probe_grey = read("probe_grey.rgb");
    let profiles = map(e.at("profiles"));
    assert!(profiles.len() >= 14, "{}", profiles.len());
    for key in ["vips_p3", "adobe", "grey_g22", "vips_srgb"] {
        assert!(profiles.contains_key(key), "{key}");
    }
    let mut off: Vec<String> = Vec::new();
    println!("{:18} {:>10} {:>10} {:>10} {:>10}", "profile", "vs lcms", "vs vips", "grey lcms", "grey vips");
    for (key, p) in profiles {
        let icc = read(p.at("file").str().unwrap());
        assert_eq!(p.at("file_sha256").str(), Some(sha256(&icc).as_str()), "{key}: changed since make.py");
        assert_eq!(colour::profile_name(Some(&icc)).unwrap().as_deref(), p.at("name").str(), "{key}: name");
        assert!(colour::lcms_opens(&icc), "{key}");
        if UNREADABLE.contains(&key.as_str()) {
            // Python fails on these (`imaging.needs_srgb` says yes, then both
            // LittleCMS and libvips refuse): never converted here either.
            assert!(p.get("lcms").is_none(), "{key}: Python converts it");
            assert!(colour::plan(Some(&icc), false).unwrap_err().needs_fallback, "{key}");
            println!("{key:18} {:>10}", "refused");
            continue;
        }
        assert_eq!(colour::profile_is_srgb(&icc).unwrap(), flag(p, "is_srgb"), "{key}: profile_is_srgb");
        let mut cells = [String::from("-"), "-".into(), "-".into(), "-".into()];
        for (grey, want) in [(false, flag(p, "needs_colour")), (true, flag(p, "needs_grey"))] {
            let plan = colour::plan(Some(&icc), grey).unwrap_or_else(|err| panic!("{key} grey={grey}: {err}"));
            assert_eq!(plan.is_some(), want, "{key} grey={grey}: needs_srgb");
            let Some(t) = plan else { continue };
            assert_eq!(t.grey(), grey && p.at("space").str() == Some("GRAY"), "{key}");
            let (input, files, at) = if t.grey() {
                (&probe_grey, ["lcms_grey", "vips_grey"], 2)
            } else if !grey {
                (&probe, ["lcms", "vips"], 0)
            } else {
                // An RGB profile on a grey picture converts as on a colour one.
                assert_eq!(converted(&t, &probe), converted(&colour::plan(Some(&icc), false).unwrap().unwrap(), &probe));
                continue;
            };
            let saved = colour::plan_saving(Some(&icc), grey).unwrap().unwrap();
            for (k, file) in files.iter().enumerate() {
                let got = converted(if k == 0 { &t } else { &saved }, input);
                let want = read(p.at(file).str().unwrap_or_else(|| panic!("{key}: no {file}")));
                let d = most(&got, &want);
                cells[at + k] = d.to_string();
                if d > TOLERANCE {
                    off.push(format!("{key}: {d} levels from {file}"));
                }
            }
        }
        println!("{key:18} {:>10} {:>10} {:>10} {:>10}", cells[0], cells[1], cells[2], cells[3]);
    }
    assert!(off.is_empty(), "{off:#?}");
}

/// What `check_variants` counted.
#[derive(Default)]
struct Tally {
    answered: usize,
    later: usize,
    names: usize,
    names_later: usize,
    converts: usize,
    /// The most levels from LittleCMS.
    worst: u8,
    /// Per Python answer: [answered, left for later].
    by_python: BTreeMap<&'static str, [usize; 2]>,
    later_why: BTreeMap<String, usize>,
    wrong: Vec<String>,
}

/// Every answer the engine gives on `list`, against Python's.
fn check_variants(list: &[Json], blob: &[u8], short: &[u8], greys: &[u8]) -> Tally {
    let mut n = Tally::default();
    macro_rules! check {
        ($cond:expr, $($fmt:tt)*) => {
            if !$cond {
                n.wrong.push(format!($($fmt)*));
            }
        };
    }
    for v in list {
        let label = v.at("label").str().unwrap();
        let at = v.at("at").num().unwrap() as usize;
        let icc = &blob[at..at + v.at("len").num().unwrap() as usize];
        let py_name = v.at("name").str();
        for (colour, key) in [(true, "png_keeps_rgb"), (false, "png_keeps_grey")] {
            let ours = colour::libpng_iccp(icc, colour).map(sha256);
            check!(ours.as_deref() == v.at(key).str(), "{label}: {key}");
        }
        if !icc.is_empty() {
            check!(colour::lcms_opens(icc) == (py_name != Some("unreadable profile")), "{label}: opens");
        }
        match colour::profile_name(Some(icc)) {
            Ok(name) => {
                check!(name.as_deref() == py_name, "{label}: name {name:?}, Python {py_name:?}");
                n.names += 1;
            }
            Err(err) => {
                assert!(err.needs_fallback, "{label}: {err}");
                n.names_later += 1;
            }
        }
        for (grey, key) in [(false, "needs_colour"), (true, "needs_grey")] {
            let python = if py_name == Some("unreadable profile") {
                "unreadable: left alone"
            } else if !flag(v, key) {
                "readable: left alone"
            } else {
                let gray = grey && v.at("space").str() == Some("GRAY");
                let (l, vv) = if gray { ("grey_lcms", "grey_vips") } else { ("short_lcms", "short_vips") };
                if v.get(l).is_some() && v.get(vv).is_some() {
                    if gray {
                        "converted (grey profile)"
                    } else {
                        "converted"
                    }
                } else {
                    "converted, but Python fails"
                }
            };
            let answer = colour::plan(Some(icc), grey);
            n.by_python.entry(python).or_default()[answer.is_err() as usize] += 1;
            match answer {
                Ok(plan) => {
                    n.answered += 1;
                    check!(plan.is_some() == flag(v, key), "{label} grey={grey}: needs_srgb {}", plan.is_some());
                    if let Some(t) = plan {
                        // Python converts this one: both its ways must work,
                        // and the engine must agree with LittleCMS.
                        let (input, l, vv) = if t.grey() {
                            (greys, "grey_lcms", "grey_vips")
                        } else {
                            (short, "short_lcms", "short_vips")
                        };
                        let lcms = v.get(l).and_then(Json::str);
                        let vips = v.get(vv).and_then(Json::str);
                        if lcms.is_none() || vips.is_none() {
                            n.wrong.push(format!("{label}: converted where Python fails"));
                            continue;
                        }
                        let d = most(&converted(&t, input), &hex(lcms.unwrap()));
                        check!(d <= TOLERANCE, "{label}: {d} levels from LittleCMS");
                        let saved = colour::plan_saving(Some(icc), grey).unwrap().unwrap();
                        let dv = most(&converted(&saved, input), &hex(vips.unwrap()));
                        check!(dv <= TOLERANCE, "{label}: {dv} levels from libvips");
                        n.worst = n.worst.max(d);
                        n.converts += 1;
                    }
                }
                Err(err) => {
                    assert!(err.needs_fallback, "{label}: {err}");
                    n.later += 1;
                    *n.later_why.entry(err.reason.clone()).or_default() += 1;
                }
            }
        }
    }
    n
}

#[test]
fn broken_and_odd_profiles_as_python_or_left_for_later() {
    let e = expect();
    let blob = read("variants.bin");
    assert_eq!(e.at("variants_sha256").str(), Some(sha256(&blob).as_str()), "variants.bin changed since make.py");
    let Json::List(list) = e.at("variants") else { panic!() };
    assert!(list.len() > 3000, "{}", list.len());
    let short: Vec<u8> = read("probe.rgb")[..72 * 3].to_vec();
    let greys = read("probe_grey.rgb");
    // (A table profile's transform takes some 15 ms to build.)
    let mut n = Tally::default();
    std::thread::scope(|s| {
        let parts: Vec<_> = list
            .chunks(list.len().div_ceil(8))
            .map(|part| s.spawn(|| check_variants(part, &blob, &short, &greys)))
            .collect();
        for part in parts {
            let t = part.join().unwrap_or_else(|p| std::panic::resume_unwind(p));
            n.answered += t.answered;
            n.later += t.later;
            n.names += t.names;
            n.names_later += t.names_later;
            n.converts += t.converts;
            n.worst = n.worst.max(t.worst);
            for (python, [yes, no]) in t.by_python {
                let sum = n.by_python.entry(python).or_default();
                *sum = [sum[0] + yes, sum[1] + no];
            }
            for (why, k) in t.later_why {
                *n.later_why.entry(why).or_default() += k;
            }
            n.wrong.extend(t.wrong);
        }
    });
    println!(
        "{} variants: needs_srgb answered {}, left for later {}; names answered {}, left {}; {} conversions \
         checked, worst {} levels from LittleCMS",
        list.len(),
        n.answered,
        n.later,
        n.names,
        n.names_later,
        n.converts,
        n.worst
    );
    for (why, k) in &n.later_why {
        println!("  later {k:5}  {why}");
    }
    for w in n.wrong.iter().take(80) {
        println!("WRONG {w}");
    }
    assert!(n.wrong.is_empty(), "{} answers differ from Python", n.wrong.len());
    for (python, [yes, no]) in &n.by_python {
        println!("  Python {python:30} engine answers {yes:5}, later {no:5}");
    }
    // A fallback for everything would pass the checks above and port
    // nothing: every profile LittleCMS refuses must be answered, and so
    // must most of those Python converts or leaves alone.
    assert_eq!(n.by_python["unreadable: left alone"][1], 0);
    for python in ["converted", "converted (grey profile)", "readable: left alone"] {
        let [yes, no] = n.by_python[python];
        assert!(yes > no * 5, "{python}: answered {yes}, later {no}");
    }
    // Where Python's own conversion fails, the engine never converts.
    assert_eq!(n.by_python.get("converted, but Python fails").map_or(0, |c| c[0]), 0);
    assert!(n.converts > 2000, "{}", n.converts);
}

#[test]
fn pictures_with_profiles_as_python() {
    let e = expect();
    let pictures = map(e.at("pictures"));
    assert!(pictures.len() >= 10, "{}", pictures.len());
    for (name, p) in pictures {
        let facts = fixture::expect(name);
        let width = facts.at("width").num().unwrap() as usize;
        let python = fs::read(fixture::dir().join(format!("{name}.rgb"))).unwrap();
        assert_eq!(p.at("rgb_sha256").str(), Some(sha256(&python).as_str()), "{name}");
        // The profile and grey flag the engine reads from the file.
        let (store, px, _) = fixture::load(&fixture::dir().join(name), fixture::PLENTY)
            .unwrap_or_else(|err| panic!("{name}: {err}"));
        let head = store.header();
        let icc = head.icc.as_deref();
        assert_eq!(sha256_opt(icc), p.at("icc_sha256").str().map(String::from), "{name}: profile");
        assert_eq!(head.grey, flag(p, "grey"), "{name}: grey");
        let plan = colour::plan(icc, head.grey).unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!(plan.is_some(), flag(p, "needs_srgb"), "{name}: needs_srgb");
        let Some(t) = plan else { continue };
        // Python's own levels[0], converted: the colour step alone.
        let mut ours = python.clone();
        t.convert_frame(&mut ours, width).unwrap();
        for file in ["lcms", "vips"] {
            let want = read(p.at(file).str().unwrap());
            let d = most(&ours, &want);
            println!("{name:28} {file}: {d}");
            assert!(d <= TOLERANCE, "{name}: {d} levels from {file}");
        }
        // And the engine's own pixels, when it reads the file exactly.
        if px == python {
            let mut frame = px.clone();
            t.convert_frame(&mut frame, width).unwrap();
            assert_eq!(frame, ours, "{name}");
        } else {
            assert!(name.ends_with(".jpg"), "{name}: only JPEGs may differ from Python");
        }
    }
}

fn sha256_opt(data: Option<&[u8]>) -> Option<String> {
    data.map(sha256)
}

#[test]
fn convert_frame_matches_convert() {
    let icc = read("vips_p3.icc");
    let t = colour::plan(Some(&icc), false).unwrap().unwrap();
    let probe = read("probe.rgb");
    let width = 7usize;
    let n = probe.len() / 3 / width * width * 3;
    let mut whole = probe[..n].to_vec();
    t.convert_frame(&mut whole, width).unwrap();
    assert_eq!(whole, converted(&t, &probe[..n]));
    let mut odd = vec![0u8; 10];
    assert!(t.convert(&mut odd).is_err());
}

/// CMYK as libvips brings it to sRGB, by every kind of profile.
#[test]
fn inks_as_libvips() {
    let e = expect();
    let (ink8, ink16) = (read("ink8.raw"), read("ink16.raw"));
    let mut off = Vec::new();
    println!("{:24} {:>6} {:>6}  {:>8}  said", "profile", "8 bit", "16 bit", "moxcms");
    for (key, p) in map(e.at("cmyk")) {
        let icc = p.at("file").str().map(read);
        let inks = Inks::new(icc.as_deref()).unwrap_or_else(|err| panic!("{key}: {err}"));
        // (The words are each program's own.)
        assert_eq!(inks.said().is_some(), p.at("said").str().is_some(), "{key}: what libvips logs: {:?}", p.at("said").str());
        let mut rgb8 = vec![0u8; ink8.len() / 4 * 3];
        inks.rgb8(&ink8, false, &mut rgb8);
        let mut rgb16 = vec![0u8; ink16.len() / 8 * 3];
        inks.rgb16(&ink16, &mut rgb16);
        let want = read(p.at("rgb8").str().unwrap());
        let d = [most(&rgb8, &want), most(&rgb16, &read(p.at("rgb16").str().unwrap()))];
        // A JPEG's samples say how much paper shows; and the pool's way.
        let paper: Vec<u8> = ink8.iter().map(|v| 255 - v).collect();
        let mut again = vec![0u8; rgb8.len()];
        inks.frame8(&paper, true, &mut again, 4, &AtomicI32::new(0)).unwrap();
        assert_eq!(again, rgb8, "{key}");
        let other = icc.as_deref().and_then(|icc| by_moxcms(icc, &ink8)).map(|got| most(&got, &want));
        println!(
            "{key:24} {:>6} {:>6}  {:>8}  {}",
            d[0],
            d[1],
            other.map_or("-".into(), |d| d.to_string()),
            inks.said().unwrap_or("")
        );
        if d.iter().any(|&d| d > INKS) {
            off.push(format!("{key}: {d:?} levels from libvips"));
        }
    }
    assert!(off.is_empty(), "{off:#?}");
}

/// A cancelled load does not bring its inks to RGB.
#[test]
fn inks_stop_when_cancelled() {
    let inks = Inks::new(None).unwrap();
    let px = vec![0u8; 4 << 18];
    let mut rgb = vec![7u8; 3 << 18];
    for cap in [1, 4] {
        let err = inks.frame8(&px, false, &mut rgb, cap, &AtomicI32::new(1)).unwrap_err();
        assert_eq!(err.kind, dfv_engine::ErrorKind::Cancelled);
        assert!(rgb.iter().all(|&v| v == 7));
    }
}

/// For the record (PHASE6_DESIGN 9.6): the inks of 24 megapixels to RGB, and
/// how long after a cancel the threads are back:
/// `cargo test --release --test colour measure_inks -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn measure_inks_24_megapixels() {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};
    let probe = read("ink8.raw");
    let px: Vec<u8> = probe.iter().copied().cycle().take(6000 * 4000 * 4).collect();
    let mut rgb = vec![0u8; 6000 * 4000 * 3];
    let inks = Inks::new(None).unwrap();
    for cap in [1, 4, 32] {
        let mut ms: Vec<f64> = (0..9)
            .map(|_| {
                let t = Instant::now();
                inks.frame8(&px, true, &mut rgb, cap, &AtomicI32::new(0)).unwrap();
                t.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        ms.sort_by(f64::total_cmp);
        // Cancelled at 40 moments spread over the time it takes.
        let mut late: Vec<f64> = (0..40)
            .map(|i| {
                let (stop, at) = (AtomicI32::new(0), Duration::from_secs_f64(ms[0] / 1e3 * (i as f64 + 0.5) / 45.0));
                std::thread::scope(|s| {
                    let work = s.spawn(|| (inks.frame8(&px, true, &mut rgb, cap, &stop).is_err(), Instant::now()));
                    std::thread::sleep(at);
                    let asked = Instant::now();
                    stop.store(1, Ordering::Relaxed);
                    let (_, back) = work.join().unwrap();
                    back.saturating_duration_since(asked).as_secs_f64() * 1e3
                })
            })
            .collect();
        late.sort_by(f64::total_cmp);
        println!("{cap:2} threads: {:6.1} ms (median of 9), back {:.2} ms after a cancel, {:.2} ms at most", ms[4], late[20], late[39]);
    }
}

/// For the record (PHASE5_DESIGN 4.8): how far moxcms's own CMYK conversion,
/// by the same profile, is from Python's on the two CMYK pictures the design
/// names; and the engine's.
#[test]
fn moxcms_on_the_two_cmyk_pictures() {
    use dfv_engine::jpeg::turbo::{Layout, Turbo};
    let icc = fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/src/colour/cmyk.icc")).unwrap();
    let inks = Inks::new(None).unwrap();
    let mut jpeg = Turbo::new().unwrap();
    let data = fs::read(fixture::dir().join("jpeg_cmyk.jpg")).unwrap();
    let f = jpeg.header(&data).unwrap();
    let mut paper = vec![0u8; f.width as usize * f.height as usize * 4];
    jpeg.decode8(&data, &mut paper, f.width as usize * 4, Layout::Cmyk).unwrap();
    let ink: Vec<u8> = paper.iter().map(|v| 255 - v).collect();
    for (name, ink) in [("jpeg_cmyk.jpg", ink), ("tif_cmyk_lzw.tif", read("tif_cmyk_lzw.inks"))] {
        let want = fs::read(fixture::dir().join(format!("{name}.rgb"))).unwrap();
        let mut ours = vec![0u8; want.len()];
        inks.rgb8(&ink, false, &mut ours);
        let theirs = by_moxcms(&icc, &ink).unwrap();
        println!("{name}: from Python's pixels, ours {} levels, moxcms's {}", most(&ours, &want), most(&theirs, &want));
        assert!(most(&ours, &want) <= INKS, "{name}");
    }
}

/// The same numbers by moxcms's own conversion, for the record: the engine
/// does not use it.
fn by_moxcms(icc: &[u8], ink8: &[u8]) -> Option<Vec<u8>> {
    use moxcms::{ColorProfile, DataColorSpace, Layout, RenderingIntent, TransformOptions};
    let from = ColorProfile::new_from_slice(icc).ok().filter(|p| p.color_space == DataColorSpace::Cmyk)?;
    let options = TransformOptions { rendering_intent: RenderingIntent::RelativeColorimetric, ..Default::default() };
    let t = from.create_transform_8bit(Layout::Rgba, &ColorProfile::new_srgb(), Layout::Rgb, options).ok()?;
    let mut out = vec![0u8; ink8.len() / 4 * 3];
    t.transform(ink8, &mut out).ok()?;
    Some(out)
}

/// The time a table profile takes (PHASE5_DESIGN 4.8), for the record:
/// `cargo test --release --test colour measure -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn measure_24_megapixels() {
    use std::time::Instant;
    let probe = read("probe.rgb");
    let frame: Vec<u8> = probe.iter().copied().cycle().take(6000 * 4000 * 3).collect();
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
    let middle = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    for name in ["tab_lut16", "tab_srgb", "tab_mab_16", "table_adobe", "adobe"] {
        let icc = read(&format!("{name}.icc"));
        let plan = middle((0..9).map(|_| { let t = Instant::now(); let _ = colour::plan(Some(&icc), false); ms(t) }).collect());
        let Some(t) = colour::plan(Some(&icc), false).unwrap() else {
            println!("{name:14} plan {plan:6.2} ms, no conversion");
            continue;
        };
        let mut px = frame.clone();
        let one = middle((0..3).map(|_| { let s = Instant::now(); t.convert(&mut px).unwrap(); ms(s) }).collect());
        let pool = middle((0..5).map(|_| { let s = Instant::now(); t.convert_frame(&mut px, 6000).unwrap(); ms(s) }).collect());
        println!("{name:14} plan {plan:6.2} ms, 24 MP on one thread {one:7.1} ms, on the pool {pool:6.1} ms");
    }
    let ink: Vec<u8> = read("ink8.raw").into_iter().cycle().take(6000 * 4000 * 4).collect();
    let mut px = vec![0u8; 6000 * 4000 * 3];
    let go = AtomicI32::new(0);
    for name in ["none", "press", "press_v4"] {
        let icc = (name != "none").then(|| read(&format!("ink_{name}.icc")));
        let plan = middle((0..9).map(|_| { let t = Instant::now(); let _ = Inks::new(icc.as_deref()); ms(t) }).collect());
        let inks = Inks::new(icc.as_deref()).unwrap();
        let one = middle((0..3).map(|_| { let s = Instant::now(); inks.frame8(&ink, true, &mut px, 1, &go).unwrap(); ms(s) }).collect());
        let pool = middle((0..5).map(|_| { let s = Instant::now(); inks.frame8(&ink, true, &mut px, 28, &go).unwrap(); ms(s) }).collect());
        println!("CMYK {name:9} plan {plan:6.2} ms, 24 MP on one thread {one:7.1} ms, on the pool {pool:6.1} ms");
    }
}
