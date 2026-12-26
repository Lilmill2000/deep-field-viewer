//! `dfv_app formats [--json]`: every kind of picture with its extensions, its
//! MIME type and what can be done with it on this PC, from `dfv_engine::kinds`,
//! and what a file saved in it keeps, from `export::extra::TABLE`. No picture is
//! looked at. R1 makes the packages' file types from the JSON.
//!
//! **The JSON** (UTF-8 on stdout; one object, a line for each kind):
//!
//! ```text
//! {"form":1,"system":"windows","kinds":[KIND,...]}
//! ```
//!
//! `form` goes up when something here is taken away or means something else;
//! new keys may come at any time. `system`: `windows`, `linux` or `macos`, which
//! `opens` and `written` hold for (on Linux they may hold for this PC only: HEIC
//! wants the system's libheif). A KIND:
//!
//! | key | what |
//! |---|---|
//! | `kind` | its name for programs, as `info --json` says it (but `pillow` for a DIB without a file header); never changes |
//! | `name` | its name for people |
//! | `tier` | 1: fast and tested in every release; 2: right, not tuned |
//! | `extensions` | in small letters with their dot, the usual one first; no two kinds share one |
//! | `mime` | its MIME type |
//! | `more_mimes` | others that its files go by (Linux' names, varieties); no two kinds share one |
//! | `opens` | it can be opened: paged to, offered by the open dialog, taken from a folder by `convert` |
//! | `saves` | the formats that write it, a list of SAVE; empty: it is only read |
//!
//! A SAVE:
//!
//! | key | what |
//! |---|---|
//! | `format` | the KEY of `--format` and `--to` |
//! | `name` | its name for people |
//! | `extensions` | those of the kind's that `convert` takes for it, the usual one first |
//! | `written` | pictures can be saved in it. If not, the rest says what it will be |
//! | `lossless` | `always`, `asked` (with `--lossless`) or `never` (JPEG's coding, few colours, `hdr`) |
//! | `transparency` | `yes`, `on or off` (for each pixel) or `no` (put on white) |
//! | `bits` | the most bits that are kept of a sample; 32: floats (those of `hdr` have about 8 bits of detail each) |
//! | `colours` | `all`, `256`, `grey` or `black and white` |
//! | `profile` | a colour profile is put in; if not, the picture is brought to sRGB |
//! | `details` | those of `exif`, `xmp` and `iptc` that it has a place for |
//! | `resolution` | pixels per inch are put in |
//! | `several` | of several pictures: `first`, `pages` or `animation` |
//! | `icon` | the largest side in pixels of an icon; null: it is none |

use dfv_engine::export::extra::{self, Alpha, Colours, Keeps, Several};
use dfv_engine::export::{self, formats};
use dfv_engine::kinds::{KindRow, KINDS};

use crate::json::{str, strs, Obj};

/// Print the list, as a table to read or as JSON. Gives the exit code.
pub fn run(json: bool) -> i32 {
    crate::say(&if json { as_json() } else { as_table() });
    crate::EXIT_DONE
}

/// One format that a kind is saved in.
struct Save {
    key: &'static str,
    /// As in the lists of the window: "PNG (lossless)".
    label: &'static str,
    exts: Vec<&'static str>,
    written: bool,
    lossless: &'static str,
    transparency: &'static str,
    colours: &'static str,
    profile: bool,
    details: Vec<&'static str>,
    several: &'static str,
    /// `keeps.bits`, as the table has it.
    bits: String,
    keeps: Keeps,
}

/// (Not inlined, and `cold`: made small, not fast. So are the ones below.)
#[cold]
#[inline(never)]
fn saves(kind: &KindRow) -> Vec<Save> {
    let mut all = Vec::new();
    for key in kind.saves {
        let format = formats::SAVE.iter().chain(&extra::MORE).find(|f| f.key == *key).expect("each is in one of them");
        let keeps = export::keeps(key).expect("each has its row");
        let places = export::places(key);
        let mut exts = Vec::new();
        for (ext, k) in [(format.ext, *key)].iter().chain(&formats::EXT_TO_KEY).chain(&formats::MORE_EXTS) {
            if k == key && kind.exts.contains(ext) && !exts.contains(ext) {
                exts.push(*ext);
            }
        }
        let mut details = Vec::new();
        for (name, there) in [("exif", places.exif), ("xmp", places.xmp), ("iptc", places.iptc)] {
            if there {
                details.push(name);
            }
        }
        all.push(Save {
            key: format.key,
            label: format.label,
            exts,
            written: extra::ready(key),
            lossless: match (format.lossless, format.quality) {
                (true, _) => "asked",
                (_, 0) if keeps.colours == Colours::All && *key != "hdr" => "always",
                _ => "never",
            },
            transparency: match keeps.alpha {
                Alpha::Yes => "yes",
                Alpha::OnOff => "on or off",
                Alpha::No => "no",
            },
            colours: match keeps.colours {
                Colours::All => "all",
                Colours::Palette => "256",
                Colours::Grey => "grey",
                Colours::BlackAndWhite => "black and white",
            },
            profile: format.icc,
            details,
            several: match keeps.several {
                Several::First => "first",
                Several::Animation => "animation",
                Several::Pages => "pages",
            },
            bits: keeps.bits.to_string(),
            keeps,
        });
    }
    all
}

/// Values of an object, by their type.
struct Of(Obj);

impl Of {
    #[inline(never)]
    fn text(&mut self, key: &'static str, value: &str) {
        self.0.put(key, str(value));
    }

    #[inline(never)]
    fn is(&mut self, key: &'static str, value: bool) {
        self.0.put(key, if value { "true" } else { "false" }.into());
    }

    #[inline(never)]
    fn number(&mut self, key: &'static str, value: u32) {
        self.0.put(key, value.to_string());
    }

    #[inline(never)]
    fn list(&mut self, key: &'static str, all: &[&str]) {
        self.0.put(key, strs(all.iter().map(|s| s.to_string())));
    }
}

#[cold]
#[inline(never)]
fn save_json(s: &Save) -> String {
    let mut o = Of(Obj::new());
    o.text("format", s.key);
    o.text("name", s.label);
    o.list("extensions", &s.exts);
    o.is("written", s.written);
    o.text("lossless", s.lossless);
    o.text("transparency", s.transparency);
    o.number("bits", s.keeps.bits.into());
    o.text("colours", s.colours);
    o.is("profile", s.profile);
    o.list("details", &s.details);
    o.is("resolution", s.keeps.ppi);
    o.text("several", s.several);
    match s.keeps.square {
        Some(side) => o.number("icon", side),
        None => _ = o.0.put("icon", "null".into()),
    }
    o.0.line()
}

#[cold]
#[inline(never)]
fn as_json() -> String {
    let mut out = format!("{{\"form\":1,\"system\":\"{}\",\"kinds\":[", std::env::consts::OS);
    for (i, k) in KINDS.iter().enumerate() {
        let mut o = Of(Obj::new());
        o.text("kind", k.key);
        o.text("name", k.name);
        o.number("tier", k.tier.into());
        o.list("extensions", k.exts);
        o.text("mime", k.mime);
        o.list("more_mimes", k.more_mimes());
        o.is("opens", k.ready());
        let saves: Vec<String> = saves(k).iter().map(save_json).collect();
        o.0.put("saves", format!("[{}]", saves.join(",")));
        out += if i > 0 { ",\n" } else { "\n" };
        out += &o.0.line();
    }
    out + "\n]}"
}

/// Rows of cells in columns as wide as they need, the last one as it comes.
#[cold]
#[inline(never)]
fn columns(rows: &[Vec<&str>]) -> String {
    let mut out = String::new();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            out += cell;
            if i + 1 < row.len() {
                let wide = rows.iter().map(|r| r[i].len()).max().unwrap_or(0);
                (cell.len()..wide + 2).for_each(|_| out.push(' '));
            }
        }
        out.push('\n');
    }
    out
}

#[cold]
#[inline(never)]
fn as_table() -> String {
    // (Each kind's cells that aren't in a table already, then each written format's.)
    let made: Vec<(Vec<Save>, String, String)> = KINDS
        .iter()
        .map(|k| {
            let mut written = saves(k);
            written.retain(|s| s.written);
            let keys: Vec<&str> = written.iter().map(|s| s.key).collect();
            let keys = if keys.is_empty() { "-".into() } else { keys.join(", ") };
            (written, keys, k.exts.join(" "))
        })
        .collect();
    let yes = |there: bool| if there { "yes" } else { "no" };
    let mut kinds = vec![vec!["Kind", "Opens", "Saved as", "Extensions"]];
    let mut formats = vec![vec!["KEY", "Lossless", "Transparency", "Bits", "Colours", "Profile", "EXIF", "XMP", "IPTC"]];
    for (k, (written, keys, exts)) in KINDS.iter().zip(&made) {
        kinds.push(vec![k.name, yes(k.ready()), keys, exts]);
        for s in written {
            // (APNG and PNG are saved the same way.)
            if formats.iter().any(|f| f[0] == s.key) {
                continue;
            }
            let has = |what| yes(s.details.contains(&what));
            formats.push(vec![s.key, s.lossless, s.transparency, &s.bits, s.colours, yes(s.profile), has("exif"), has("xmp"), has("iptc")]);
        }
    }
    format!("{}\nWhat a saved file keeps, by its KEY (32 bits: floats):\n\n{}", columns(&kinds), columns(&formats).trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (What the JSON says is held against the tables by tests/cli_formats.rs.)
    #[test]
    fn every_kind_and_format_is_in_both_lists() {
        let (json, table) = (as_json(), as_table());
        assert_eq!(json.lines().count(), KINDS.len() + 2);
        for (k, line) in KINDS.iter().zip(json.lines().skip(1)) {
            assert!(line.starts_with(&format!("{{\"kind\":\"{}\",\"name\":\"{}\",", k.key, k.name)), "{line}");
            assert!(table.lines().any(|l| l.starts_with(&format!("{} ", k.name)) && l.ends_with(&k.exts.join(" "))), "{}", k.name);
        }
        for f in extra::TABLE.iter() {
            assert!(json.contains(&format!("{{\"format\":\"{}\",", f.key)), "{}", f.key);
            let line = table.lines().find(|l| l.starts_with(&format!("{} ", f.key)));
            assert_eq!(line.is_some(), extra::ready(f.key), "{}", f.key);
            // (Behind KEY, how it is without loss, and transparency, which is of up to three words.)
            let bits = line.map(|l| l.split_whitespace().skip(2).find_map(|w| w.parse().ok()));
            assert!(bits.is_none_or(|bits| bits == Some(f.keeps.bits)), "{}: {line:?}", f.key);
        }
    }
}
