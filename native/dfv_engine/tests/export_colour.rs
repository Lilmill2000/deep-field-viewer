//! colour_plan and the embedded sRGB profile against the Python engine
//! (PHASE2_DESIGN §4.5, §8.4; fixtures from tests/fixtures/make_export.py).

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use common::{fixture, sha256, Json, Parser};
use dfv_engine::colour::srgb_already;
use dfv_engine::export::colour_plan::{colour_plan, srgb_profile_bytes, Colour, Embed};
use dfv_engine::export::formats;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures").join("export")
}

fn read(name: &str) -> Vec<u8> {
    let path = dir().join(name);
    fs::read(&path).unwrap_or_else(|e| {
        panic!(r"{} ({e}): run .venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make_export.py", path.display())
    })
}

fn load(name: &str) -> Json {
    Parser::parse(&String::from_utf8(read(name)).unwrap())
}

fn list(j: &Json) -> &[Json] {
    match j {
        Json::List(v) => v,
        other => panic!("not a list: {other:?}"),
    }
}

fn boolean(j: &Json) -> bool {
    match j {
        Json::Bool(b) => *b,
        other => panic!("not a bool: {other:?}"),
    }
}

#[test]
fn srgb_profile_is_pythons() {
    let fixture = read("srgb.icc");
    let index = load("index.json");
    let want = index.at("srgb_icc");
    assert_eq!(srgb_profile_bytes(), &fixture[..]);
    assert_eq!(srgb_profile_bytes().len(), 588);
    assert_eq!(want.at("bytes").num(), Some(588.0));
    assert_eq!(sha256(srgb_profile_bytes()), want.at("sha256").str().unwrap());
    println!("srgb.icc: 588 bytes, sha256 {}", sha256(srgb_profile_bytes()));
}

#[test]
fn colour_plan_like_python() {
    let j = load("colour_plan.json");
    let mut profiles: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut without = 0;
    for name in list(j.at("profiles")) {
        let name = name.str().unwrap();
        if fixture::windows_own(&dir().join(format!("profiles/{name}.icc"))) {
            without += 1;
        } else {
            profiles.insert(name.into(), read(&format!("profiles/{name}.icc")));
        }
    }
    profiles.insert(String::new(), Vec::new());
    let (mut equal, mut no_way) = (0, BTreeMap::<String, usize>::new());
    for case in list(j.at("cases")) {
        let key = case.at("profile").str().map(str::to_string);
        if key.as_ref().is_some_and(|k| !profiles.contains_key(k)) {
            continue;
        }
        let icc = key.as_ref().map(|k| profiles[k].as_slice());
        let colour = match case.at("colour").str().unwrap() {
            "srgb" => Colour::Srgb,
            _ => Colour::Auto,
        };
        let fkey = case.at("key").str().unwrap();
        let fmt = formats::save(fkey).unwrap();
        // (Python's PDF had no profile and only a JPEG's colours, and its JPEG 2000
        // and JPEG XR no profile: here they are as TIFF is.)
        if matches!(fkey, "pdf" | "jp2" | "jxr") {
            let (grey, tiff) = (boolean(case.at("grey")), formats::save("tiff").unwrap());
            for lossless in [false, true] {
                let plans = [fmt, tiff].map(|f| colour_plan(icc, colour, f, grey, lossless).map(|p| (p.convert, format!("{:?}", p.embed), p.note)));
                match plans {
                    [Ok(ours), Ok(tiff)] => assert_eq!(ours, tiff, "{fkey}, {key:?}, {colour:?}, grey {grey}"),
                    [ours, tiff] => assert!(ours.is_err() && tiff.is_err()),
                }
            }
            continue;
        }
        let (grey, lossless) = (boolean(case.at("grey")), boolean(case.at("lossless")));
        let what = format!("colour_plan({key:?}, {colour:?}, {fkey}, grey {grey}, lossless {lossless})");
        match colour_plan(icc, colour, fmt, grey, lossless) {
            // No way leads from the profile: Python's conversion would fail in
            // the save, and here the numbers are saved as they are, and it is
            // said (P5-9).
            Ok(plan) if boolean(case.at("convert")) && icc.is_some_and(|icc| srgb_already(icc).is_none()) => {
                assert!(!plan.convert && plan.embed != Embed::Source && plan.note.contains("can't be used"), "{what}: {}", plan.note);
                *no_way.entry(key.unwrap()).or_default() += 1;
            }
            Ok(plan) => {
                let embed = match plan.embed {
                    Embed::Nothing => None,
                    Embed::Srgb => Some("srgb"),
                    Embed::Source => Some("source"),
                };
                assert_eq!(plan.convert, boolean(case.at("convert")), "{what}");
                assert_eq!(embed, case.at("embed").str(), "{what}");
                assert_eq!(plan.note, case.at("note").str().unwrap(), "{what}");
                equal += 1;
            }
            Err(e) => panic!("{what}: {e}"),
        }
    }
    println!("colour_plan: {equal} answers equal; saved as they are: {no_way:?}");
    // (Two of the profiles are Windows' own, and are not on every machine.)
    assert!(equal > if without > 0 { 1500 } else { 2000 }, "{equal}");
}
