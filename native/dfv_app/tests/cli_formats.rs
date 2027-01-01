//! `dfv_app formats` and `formats --json`, run as the exe: the JSON against
//! `dfv_engine::kinds` and `export::extra::TABLE`, field by field (P6-F4).
//! That each kind opens and is saved: tests_native/test_formats.py.

use std::process::Command;

use dfv_engine::export::extra::{self, Alpha, Colours, Several};
use dfv_engine::export::{self, formats};
use dfv_engine::kinds::KINDS;

#[path = "../../dfv_engine/tests/common/mod.rs"]
mod common;
use common::{Json, Parser};

fn told(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_dfv_app")).args(args).output().unwrap();
    assert_eq!((out.status.code(), out.stderr.as_slice()), (Some(0), &b""[..]));
    String::from_utf8(out.stdout).unwrap()
}

fn list(j: &Json) -> &[Json] {
    let Json::List(all) = j else { panic!("no list: {j:?}") };
    all
}

fn words(j: &Json) -> Vec<&str> {
    list(j).iter().map(|s| s.str().unwrap()).collect()
}

fn keys(j: &Json) -> Vec<&str> {
    let Json::Map(m) = j else { panic!("no object: {j:?}") };
    m.keys().map(String::as_str).collect()
}

#[test]
fn the_json_is_the_tables() {
    let text = told(&["formats", "--json"]);
    // One document, which is also a line for each kind.
    assert_eq!(text.lines().count(), KINDS.len() + 2);
    let json = Parser::parse(&text);
    assert_eq!(keys(&json), ["form", "kinds", "system"]);
    assert_eq!((json.at("form").num(), json.at("system").str()), (Some(1.0), Some(std::env::consts::OS)));
    let kinds = list(json.at("kinds"));
    assert_eq!(kinds.len(), KINDS.len());
    let mut saved = Vec::new();
    for (k, j) in KINDS.iter().zip(kinds) {
        assert_eq!(keys(j), ["extensions", "kind", "mime", "more_mimes", "name", "opens", "saves", "tier"]);
        assert_eq!((j.at("kind").str(), j.at("name").str(), j.at("mime").str()), (Some(k.key), Some(k.name), Some(k.mime)));
        assert_eq!((j.at("tier").num(), j.at("opens")), (Some(f64::from(k.tier)), &Json::Bool(k.ready())), "{}", k.key);
        assert_eq!((words(j.at("extensions")), words(j.at("more_mimes"))), (k.exts.to_vec(), k.more_mimes().to_vec()));
        let saves = list(j.at("saves"));
        assert_eq!(saves.iter().map(|s| s.at("format").str().unwrap()).collect::<Vec<_>>(), k.saves, "{}", k.key);
        for (key, s) in k.saves.iter().zip(saves) {
            assert_eq!(keys(s), ["bits", "colours", "details", "extensions", "format", "icon", "lossless", "name", "profile", "resolution", "several", "transparency", "written"]);
            let (row, format) = (extra::of(key).unwrap(), formats::SAVE.iter().chain(&extra::MORE).find(|f| f.key == *key).unwrap());
            saved.push(row.key);
            assert_eq!((s.at("written"), s.at("name").str()), (&Json::Bool(formats::save(key).is_some()), Some(format.label)), "{key}");
            let keeps = export::keeps(key).unwrap();
            // What is written today is what the row says, or less.
            let rank = |a| [Alpha::No, Alpha::OnOff, Alpha::Yes].iter().position(|x| *x == a);
            assert!(keeps.bits <= row.keeps.bits && rank(keeps.alpha) <= rank(row.keeps.alpha) && keeps.colours == row.keeps.colours, "{key}");
            let alpha = match keeps.alpha {
                Alpha::Yes => "yes",
                Alpha::OnOff => "on or off",
                Alpha::No => "no",
            };
            let colours = match keeps.colours {
                Colours::All => "all",
                Colours::Palette => "256",
                Colours::Grey => "grey",
                Colours::BlackAndWhite => "black and white",
            };
            assert_eq!((s.at("transparency").str(), s.at("colours").str(), s.at("bits").num()), (Some(alpha), Some(colours), Some(f64::from(keeps.bits))), "{key}");
            assert_eq!((s.at("profile"), s.at("resolution")), (&Json::Bool(format.icc), &Json::Bool(keeps.ppi)), "{key}");
            assert_eq!(s.at("icon").num(), keeps.square.map(f64::from), "{key}");
            let there = export::places(key);
            let details = [(there.exif, "exif"), (there.xmp, "xmp"), (there.iptc, "iptc")];
            assert_eq!(words(s.at("details")), details.iter().filter(|d| d.0).map(|d| d.1).collect::<Vec<_>>(), "{key}");
            let several = match *key {
                "gif" | "webp" | "png" => (Several::Animation, Some("animation")),
                "tiff" | "pdf" => (Several::Pages, Some("pages")),
                _ => (Several::First, Some("first")),
            };
            assert_eq!((keeps.several, s.at("several").str()), several, "{key}");
            // Its names are the kind's, and are saved in this format.
            let exts = words(s.at("extensions"));
            assert!(exts[0] == format.ext || k.key == "apng", "{key}");
            for ext in exts {
                assert!(k.exts.contains(&ext), "{key}: {ext}");
                let by_name = formats::format_for_path(std::path::Path::new(&format!("a{ext}")));
                assert_eq!(by_name.map(|f| f.key), formats::save(key).map(|f| f.key), "{ext}");
            }
        }
    }
    saved.sort_unstable();
    saved.dedup();
    assert_eq!(saved.len(), extra::TABLE.len(), "every format is some kind's");
}

#[test]
fn the_table_names_every_kind_and_format() {
    let text = told(&["formats"]);
    assert!(text.lines().next().unwrap().starts_with("Kind"));
    for k in &KINDS {
        let line = text.lines().find(|l| l.starts_with(&format!("{}  ", k.name))).unwrap_or_else(|| panic!("{}", k.name));
        assert!(line.contains(if k.ready() { "  yes  " } else { "  no  " }) && line.ends_with(&k.exts.join(" ")), "{line}");
    }
    for r in extra::TABLE.iter().filter(|r| extra::ready(r.key)) {
        assert!(text.lines().any(|l| l.starts_with(&format!("{} ", r.key))), "{}", r.key);
    }
}
