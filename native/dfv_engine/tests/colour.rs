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
//! - About 3,600 broken and odd variants: each has an answer, and what is
//!   converted is within 2 levels of LittleCMS; one there is no way from is
//!   left alone, and so is its picture (P5-9).
//! - CMYK numbers with every kind of profile a CMYK picture may carry, as
//!   libvips brings them to sRGB (within 1 level: `fixture::INKS`), and
//!   whether it logs a line of the profile.
//! - Picture fixtures with profiles: the profile the engine reads from the
//!   file, and levels[0] converted as Python converts it.
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicI32;

use common::fixture::{self, INKS};
use common::{sha256, Json, Parser};
use dfv_engine::colour::cmyk::Inks;
use dfv_engine::colour::{self, ToSrgb};
use dfv_engine::{How, Store};

/// SPEED_PLAN 1.8: within 2 levels of today's output.
const TOLERANCE: u8 = 2;

/// The fixture profiles LittleCMS opens but can't convert from: a table it
/// can't read, and none that a relative colorimetric transform can use.
const UNREADABLE: [&str; 2] = ["tab_unreadable", "tab_a2b2_only"];

/// Profiles whose tables are noise, or no colours: the picture is shown as it is.
const WILD: [&str; 4] = ["tab_mab_b_only", "tab_noise8", "tab_noise16", "tab_noise_float"];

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
        if fixture::windows_own(&dir().join(p.at("file").str().unwrap())) {
            continue;
        }
        let icc = read(p.at("file").str().unwrap());
        assert_eq!(p.at("file_sha256").str(), Some(sha256(&icc).as_str()), "{key}: changed since make.py");
        assert_eq!(colour::profile_name(Some(&icc)).unwrap().as_deref(), p.at("name").str(), "{key}: name");
        assert!(colour::lcms_opens(&icc), "{key}");
        if UNREADABLE.contains(&key.as_str()) {
            // Python fails on these (`imaging.needs_srgb` says yes, then both
            // LittleCMS and libvips refuse): never converted here either.
            assert!(p.get("lcms").is_none(), "{key}: Python converts it");
            assert!(colour::plan(Some(&icc), false).unwrap().is_none(), "{key}");
            println!("{key:18} {:>10}", "left alone");
            continue;
        }
        assert_eq!(colour::profile_is_srgb(&icc).unwrap(), flag(p, "is_srgb"), "{key}: profile_is_srgb");
        let mut cells = [String::from("-"), "-".into(), "-".into(), "-".into()];
        for (grey, want) in [(false, flag(p, "needs_colour")), (true, flag(p, "needs_grey"))] {
            // (As LittleCMS has it, whatever it is.)
            let plan = colour::way(Some(&icc), grey).unwrap_or_else(|err| panic!("{key} grey={grey}: {err}"));
            assert_eq!(plan.is_some(), want, "{key} grey={grey}: needs_srgb");
            let shown = colour::plan(Some(&icc), grey).unwrap();
            assert_eq!(shown.is_some(), want && !WILD.contains(&key.as_str()), "{key} grey={grey}: shown by it");
            let Some(t) = plan else { continue };
            assert_eq!(t.grey(), grey && p.at("space").str() == Some("GRAY"), "{key}");
            let (input, files, at) = if t.grey() {
                (&probe_grey, ["lcms_grey", "vips_grey"], 2)
            } else if !grey {
                (&probe, ["lcms", "vips"], 0)
            } else {
                // An RGB profile on a grey picture converts as on a colour one.
                assert_eq!(converted(&t, &probe), converted(&colour::way(Some(&icc), false).unwrap().unwrap(), &probe));
                continue;
            };
            let saved = colour::plan_saving(Some(&icc), grey).unwrap();
            assert_eq!(saved.is_some(), shown.is_some(), "{key} grey={grey}: saved by it");
            for (k, file) in files.iter().enumerate() {
                // (A wild one is saved as it is: nothing to hold against libvips.)
                let Some(way) = (if k == 0 { Some(&t) } else { saved.as_ref() }) else { continue };
                let got = converted(way, input);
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
    names: usize,
    /// Profiles named another way than Python has it.
    named: BTreeSet<String>,
    converts: usize,
    /// The most levels from LittleCMS.
    worst: u8,
    /// Per Python answer: how many the engine converts, and leaves alone.
    by_python: BTreeMap<&'static str, [usize; 2]>,
    /// Profiles Python converts from and the engine doesn't.
    unconverted: BTreeSet<String>,
    /// Those that would paint wild colours, here as in Python: not used.
    wild: BTreeSet<String>,
    wrong: Vec<String>,
}

/// What the engine makes of `list`, against Python.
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
        let name = colour::profile_name(Some(icc)).unwrap_or_else(|e| panic!("{label}: {e}"));
        n.names += 1;
        if name.as_deref() != py_name {
            n.named.insert(format!("{label}: {name:?}, Python {py_name:?}"));
        }
        for (grey, key) in [(false, "needs_colour"), (true, "needs_grey")] {
            let gray = grey && v.at("space").str() == Some("GRAY");
            let (l, vv) = if gray { ("grey_lcms", "grey_vips") } else { ("short_lcms", "short_vips") };
            let python = if py_name == Some("unreadable profile") {
                "unreadable: left alone"
            } else if !flag(v, key) {
                "readable: left alone"
            } else if v.get(l).is_none() || v.get(vv).is_none() {
                "converted, but Python fails"
            } else if gray {
                "converted (grey profile)"
            } else {
                "converted"
            };
            // (Whatever is wrong with a profile, its picture is shown.)
            let plan = colour::way(Some(icc), grey).unwrap_or_else(|e| panic!("{label} grey={grey}: {e}"));
            if plan.is_some() && colour::plan(Some(icc), grey).unwrap().is_none() {
                n.wild.insert(label.to_string());
            }
            n.by_python.entry(python).or_default()[plan.is_none() as usize] += 1;
            let Some(t) = plan else {
                if python.starts_with("converted") && python != "converted, but Python fails" {
                    n.unconverted.insert(label.to_string());
                }
                continue;
            };
            if !python.starts_with("converted") || python == "converted, but Python fails" {
                n.wrong.push(format!("{label} grey={grey}: converted, and Python: {python}"));
                continue;
            }
            assert_eq!(t.grey(), gray, "{label}");
            let input = if gray { greys } else { short };
            let d = most(&converted(&t, input), &hex(v.at(l).str().unwrap()));
            check!(d <= TOLERANCE, "{label}: {d} levels from LittleCMS");
            if let Some(saved) = colour::plan_saving(Some(icc), grey).unwrap() {
                let dv = most(&converted(&saved, input), &hex(v.at(vv).str().unwrap()));
                check!(dv <= TOLERANCE, "{label}: {dv} levels from libvips");
            }
            n.worst = n.worst.max(d);
            n.converts += 1;
        }
    }
    n
}

/// No broken or odd profile keeps a picture from being shown, and none gives
/// it other colours than LittleCMS: what the engine converts is as LittleCMS
/// has it, and the rest is shown as it is (P5-9).
#[test]
fn broken_and_odd_profiles() {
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
            n.names += t.names;
            n.named.extend(t.named);
            n.converts += t.converts;
            n.worst = n.worst.max(t.worst);
            for (python, [yes, no]) in t.by_python {
                let sum = n.by_python.entry(python).or_default();
                *sum = [sum[0] + yes, sum[1] + no];
            }
            n.unconverted.extend(t.unconverted);
            n.wild.extend(t.wild);
            n.wrong.extend(t.wrong);
        }
    });
    println!(
        "{} variants: {} names, {} other than Python's; {} conversions checked, worst {} levels from LittleCMS; \
         {} that Python converts are shown as they are, and {} whose colours would be wild",
        list.len(),
        n.names,
        n.named.len(),
        n.converts,
        n.worst,
        n.unconverted.len(),
        n.wild.len()
    );
    for name in &n.named {
        println!("  named {name}");
    }
    for label in &n.unconverted {
        println!("  unconverted {label}");
    }
    for (python, [yes, no]) in &n.by_python {
        println!("  Python {python:30} engine converts {yes:5}, leaves {no:5}");
    }
    for w in n.wrong.iter().take(80) {
        println!("WRONG {w}");
    }
    assert!(n.wrong.is_empty(), "{} answers differ from Python", n.wrong.len());
    // (Nothing converted would pass the checks above.)
    for python in ["converted", "converted (grey profile)"] {
        let [yes, no] = n.by_python[python];
        assert!(yes > no * 20, "{python}: {yes} converted, {no} not");
    }
    assert!(n.converts > 2000 && n.named.len() < 40, "{}, {}", n.converts, n.named.len());
    // (Tables with a byte changed, nearly all.)
    assert!((150..300).contains(&n.wild.len()), "{:?}", n.wild);
}

/// Every broken and odd profile in a JPEG, a PNG and a TIFF: the picture opens
/// with its own pixels, and is saved both ways of the colours (P5-9). Run once:
/// `cargo test --release --test colour in_a_jpeg -- --ignored --nocapture`.
#[test]
#[ignore = "takes minutes"]
fn every_profile_in_a_jpeg_a_png_and_a_tiff() {
    use dfv_engine::export::{self, formats, geometry::View, jpeg, png, tiff, Colour, Request};
    static NEVER: AtomicI32 = AtomicI32::new(0);
    let (e, blob, probe) = (expect(), read("variants.bin"), read("probe.rgb"));
    let Json::List(list) = e.at("variants") else { panic!() };
    let (w, h) = (24u32, 16u32);
    let px = &probe[..(w * h * 3) as usize];
    let write = |to: &std::path::Path, icc: Option<&[u8]>| {
        let v = View { data: px, stride: w as usize * 3, w, h };
        match to.extension().unwrap().to_str().unwrap() {
            "jpg" => jpeg::write(to, &v, 95, (1, 1), icc, 300.0, 1, &NEVER),
            "png" => png::write(to, &v, icc, 300.0, 1, &NEVER),
            _ => tiff::write(to, &v, icc, 300.0, 1, formats::TIFF_CLASSIC_MAX, &NEVER),
        }
        .unwrap_or_else(|e| panic!("{}: {e:?}", to.display()))
    };
    let dir = std::env::temp_dir().join(format!("dfv-profiles-{}", std::process::id()));
    // [files, with a profile, converted, saved, converted by more than 64 levels on average]
    let count = |part: &[Json], dir: PathBuf| {
        fs::create_dir_all(&dir).unwrap();
        let (mut n, mut wrong) = ([0usize; 5], Vec::new());
        for ext in ["jpg", "png", "tif"] {
            let file = dir.join(format!("a.{ext}"));
            write(&file, None);
            let (_, plain, _) = fixture::load(&file, fixture::PLENTY).unwrap();
            for v in part {
                let label = v.at("label").str().unwrap();
                let at = v.at("at").num().unwrap() as usize;
                let icc = &blob[at..at + v.at("len").num().unwrap() as usize];
                write(&file, Some(icc));
                n[0] += 1;
                let (store, mut shown, outcome) = match fixture::load(&file, fixture::PLENTY) {
                    Ok(all) => all,
                    Err(e) => {
                        wrong.push(format!("{ext} {label}: refused: {e}"));
                        continue;
                    }
                };
                if shown != plain || outcome.warning.is_some() {
                    wrong.push(format!("{ext} {label}: another picture, {:?}", outcome.warning));
                }
                let head = store.header();
                n[1] += usize::from(head.icc.is_some());
                match colour::plan(head.icc.as_deref(), head.grey) {
                    Ok(Some(t)) => {
                        t.convert(&mut shown).unwrap();
                        n[2] += 1;
                        let off: u64 = shown.iter().zip(&plain).map(|(a, b)| a.abs_diff(*b) as u64).sum();
                        n[4] += usize::from(off > 64 * plain.len() as u64);
                    }
                    Ok(None) => {}
                    Err(e) => wrong.push(format!("{ext} {label}: {e}")),
                }
                for colour in [Colour::Srgb, Colour::Auto] {
                    let store = std::sync::Arc::new(Store::open_to_save(&file, fixture::PLENTY, How::default()).unwrap());
                    let req = Request { threads: 1, colour, ..Request::new(formats::save("png").unwrap()) };
                    match export::save(&store, &req, &dir.join("out.png"), &NEVER) {
                        Ok(_) => n[3] += 1,
                        Err(e) => wrong.push(format!("{ext} {label}: not saved ({colour:?}): {e:?}")),
                    }
                }
            }
        }
        (n, wrong)
    };
    let (mut n, mut wrong) = ([0; 5], Vec::new());
    std::thread::scope(|s| {
        let parts: Vec<_> = list.chunks(list.len().div_ceil(4)).enumerate().map(|(i, part)| s.spawn({ let (count, dir) = (&count, dir.join(i.to_string())); move || count(part, dir) })).collect();
        for part in parts {
            let (m, w) = part.join().unwrap_or_else(|p| std::panic::resume_unwind(p));
            n.iter_mut().zip(m).for_each(|(n, m)| *n += m);
            wrong.extend(w);
        }
    });
    fs::remove_dir_all(&dir).unwrap();
    println!("{} files, {} read with a profile, {} converted ({} of them far), {} saves", n[0], n[1], n[2], n[4], n[3]);
    for w in wrong.iter().take(60) {
        println!("WRONG {w}");
    }
    assert!(wrong.is_empty() && n[0] == 3 * list.len() && n[3] == 2 * n[0] && n[4] == 0, "{} wrong", wrong.len());
}

#[test]
fn pictures_with_profiles_as_python() {
    let e = expect();
    let pictures = map(e.at("pictures"));
    assert!(pictures.len() >= 10, "{}", pictures.len());
    for (name, p) in pictures {
        if fixture::windows_own(&fixture::dir().join(name)) {
            continue;
        }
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
    let general = {
        let mut rgb = vec![0u8; ink8.len() / 4 * 3];
        Inks::new(None).unwrap().rgb8(&ink8, false, &mut rgb);
        rgb
    };
    let as_they_are: Vec<u8> = ink8.chunks_exact(4).flat_map(|p| p[..3].to_vec()).collect();
    let mut no_way = 0;
    for (key, p) in map(e.at("cmyk")) {
        if p.at("file").str().is_some_and(|f| fixture::windows_own(&dir().join(f))) {
            continue;
        }
        let icc = p.at("file").str().map(read);
        let inks = Inks::way(icc.as_deref()).unwrap_or_else(|err| panic!("{key}: {err}"));
        // (A press's profile is one to go by.)
        if ["none", "press", "windows_swop"].iter().any(|real| key.starts_with(real)) {
            assert_eq!(Inks::new(icc.as_deref()).unwrap().said(), inks.said(), "{key}");
        }
        if read(p.at("rgb8").str().unwrap()) == as_they_are {
            // libvips finds no way from the profile, and takes the inks for red,
            // green and blue: wild colours. Here the general profile is used, and
            // it is said (P5-9); four inks that aren't named go by their own table.
            let mut rgb = vec![0u8; general.len()];
            inks.rgb8(&ink8, false, &mut rgb);
            let own = key == "four_colours";
            assert!(rgb != as_they_are && (rgb == general) != own && inks.said().is_none() == own, "{key}: {:?}", inks.said());
            println!("{key:24} {:>6} {:>6}  {:>8}  {}", "-", "-", "-", inks.said().unwrap_or(""));
            no_way += 1;
            continue;
        }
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
    assert!(off.is_empty() && no_way >= 15, "{no_way}: {off:#?}");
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
