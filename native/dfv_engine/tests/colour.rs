//! T17 (SPEED_PLAN 1.8): colour profiles (`src/colour/`) against the
//! Python app, on what `tests/fixtures/make.py` writes into `colour/`
//! (`make_colour_t17`).
//!
//! - Every profile (libvips' own Display P3 and sRGB, Windows' sRGB and SWOP
//!   CMYK, LittleCMS's sRGB, and hand-built Adobe RGB, P3, ProPhoto, linear,
//!   grey and table profiles): the name, `profile_is_srgb` and `needs_srgb`
//!   for a colour and a grey picture exactly as Python, and the conversion
//!   within 2 levels of LittleCMS (the window) and of libvips (export and
//!   the preview) on 44,000 probe colours.
//! - About 2,000 broken and odd variants: where the engine answers, the
//!   answer is Python's (name, `needs_srgb`, and the conversion within 2 of
//!   LittleCMS); where it cannot be sure, it says needs_fallback.
//! - Picture fixtures with profiles: the profile the engine reads from the
//!   file, and levels[0] converted as Python converts it.
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first.

mod common;

use std::fs;
use std::path::PathBuf;

use common::fixture;
use common::{sha256, Json, Parser};
use dfv_engine::colour::{self, ToSrgb};

/// SPEED_PLAN 1.8: within 2 levels of today's output.
const TOLERANCE: u8 = 2;

/// The fixture profiles made of tables (A2Bx), which the engine leaves for
/// later.
const TABLES: [&str; 2] = ["table_adobe", "table_two"];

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

fn map(j: &Json) -> &std::collections::BTreeMap<String, Json> {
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
    println!("{:18} {:>10} {:>10} {:>10} {:>10}", "profile", "vs lcms", "vs vips", "grey lcms", "grey vips");
    for (key, p) in profiles {
        let icc = read(p.at("file").str().unwrap());
        assert_eq!(p.at("file_sha256").str(), Some(sha256(&icc).as_str()), "{key}: changed since make.py");
        assert_eq!(colour::profile_name(Some(&icc)).unwrap().as_deref(), p.at("name").str(), "{key}: name");
        assert!(colour::lcms_opens(&icc), "{key}");
        if TABLES.contains(&key.as_str()) {
            // Table (A2Bx) profiles: LittleCMS's road through them is not
            // ported, so every answer that needs it is left for later.
            assert!(colour::profile_is_srgb(&icc).unwrap_err().needs_fallback, "{key}");
            assert!(colour::plan(Some(&icc), false).unwrap_err().needs_fallback, "{key}");
            assert!(colour::plan(Some(&icc), true).unwrap_err().needs_fallback, "{key}");
            println!("{key:18} {:>10}", "later");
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
            let got = converted(&t, input);
            for (k, file) in files.iter().enumerate() {
                let want = read(p.at(file).str().unwrap_or_else(|| panic!("{key}: no {file}")));
                let d = most(&got, &want);
                cells[at + k] = d.to_string();
                assert!(d <= TOLERANCE, "{key}: {d} levels from {file}");
            }
        }
        println!("{key:18} {:>10} {:>10} {:>10} {:>10}", cells[0], cells[1], cells[2], cells[3]);
    }
}

#[test]
fn broken_and_odd_profiles_as_python_or_left_for_later() {
    let e = expect();
    let blob = read("variants.bin");
    assert_eq!(e.at("variants_sha256").str(), Some(sha256(&blob).as_str()), "variants.bin changed since make.py");
    let Json::List(list) = e.at("variants") else { panic!() };
    assert!(list.len() > 1500, "{}", list.len());
    let short: Vec<u8> = read("probe.rgb")[..72 * 3].to_vec();
    let greys = read("probe_grey.rgb");
    let (mut answered, mut later, mut names, mut names_later, mut converts, mut worst) = (0, 0, 0, 0, 0, 0u8);
    // Per Python answer: [answered, left for later].
    let mut by_python = std::collections::BTreeMap::<&str, [usize; 2]>::new();
    let mut later_why = std::collections::BTreeMap::<String, usize>::new();
    let mut wrong: Vec<String> = Vec::new();
    macro_rules! check {
        ($cond:expr, $($fmt:tt)*) => {
            if !$cond {
                wrong.push(format!($($fmt)*));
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
                names += 1;
            }
            Err(err) => {
                assert!(err.needs_fallback, "{label}: {err}");
                names_later += 1;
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
            by_python.entry(python).or_default()[answer.is_err() as usize] += 1;
            match answer {
                Ok(plan) => {
                    answered += 1;
                    check!(plan.is_some() == flag(v, key), "{label} grey={grey}: needs_srgb {}", plan.is_some());
                    if let Some(t) = plan {
                        // Python converts this one: both its ways must work,
                        // and the engine must agree with LittleCMS.
                        let (input, l, vv) = if t.grey() {
                            (&greys, "grey_lcms", "grey_vips")
                        } else {
                            (&short, "short_lcms", "short_vips")
                        };
                        let lcms = v.get(l).and_then(Json::str);
                        let vips = v.get(vv).and_then(Json::str);
                        if lcms.is_none() || vips.is_none() {
                            wrong.push(format!("{label}: converted where Python fails"));
                            continue;
                        }
                        let got = converted(&t, input);
                        let d = most(&got, &hex(lcms.unwrap()));
                        check!(d <= TOLERANCE, "{label}: {d} levels from LittleCMS");
                        let dv = most(&got, &hex(vips.unwrap()));
                        check!(dv <= TOLERANCE, "{label}: {dv} levels from libvips");
                        worst = worst.max(d);
                        converts += 1;
                    }
                }
                Err(err) => {
                    assert!(err.needs_fallback, "{label}: {err}");
                    later += 1;
                    *later_why.entry(err.reason.clone()).or_default() += 1;
                }
            }
        }
    }
    println!(
        "{} variants: needs_srgb answered {answered}, left for later {later}; names answered {names}, \
         left {names_later}; {converts} conversions checked, worst {worst} levels from LittleCMS",
        list.len()
    );
    for (why, n) in &later_why {
        println!("  later {n:5}  {why}");
    }
    for w in wrong.iter().take(80) {
        println!("WRONG {w}");
    }
    assert!(wrong.is_empty(), "{} answers differ from Python", wrong.len());
    for (python, [yes, no]) in &by_python {
        println!("  Python {python:30} engine answers {yes:5}, later {no:5}");
    }
    // A fallback for everything would pass the checks above and port
    // nothing: every profile LittleCMS refuses must be answered, and so
    // must most of those Python converts or leaves alone.
    assert_eq!(by_python["unreadable: left alone"][1], 0);
    for python in ["converted", "converted (grey profile)", "readable: left alone"] {
        let [yes, no] = by_python[python];
        assert!(yes > no * 2, "{python}: answered {yes}, later {no}");
    }
    // Where Python's own conversion fails, the engine never converts.
    assert_eq!(by_python.get("converted, but Python fails").map_or(0, |c| c[0]), 0);
    assert!(converts > 100, "{converts}");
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
