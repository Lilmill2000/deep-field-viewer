//! `dfv_app formats [--json]`: every kind of picture with its extensions, its
//! MIME type and what can be done with it on this PC, from `dfv_engine::kinds`,
//! and what a file saved in it keeps, from `export::extra::TABLE`. No picture is
//! looked at. The JSON, of which R1 makes the packages' file types, is described in
//! `dfv_jobs::list`.

use dfv_engine::kinds::KINDS;

use dfv_jobs::list::{as_json, saves, Save};

/// Print the list, as a table to read or as JSON. Gives the exit code.
pub fn run(json: bool) -> i32 {
    crate::say(&if json { as_json() } else { as_table() });
    crate::EXIT_DONE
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
    use dfv_engine::export::extra;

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
