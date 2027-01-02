//! P6-S4: whatever is Windows' stands in a file or a block that only Windows
//! compiles (PHASE6_DESIGN 9.1). It reads the engine's sources, as the
//! viewer's test of the same kind does (`dfv_app/src/viewer/mod.rs`), so it
//! says so on Windows too, where such a line compiles. And no message that
//! another system shows speaks of Windows, its drives or its Store (P6-S5).

use std::path::{Path, PathBuf};

/// The lines of `text` without their comments and without what stands in
/// strings and characters: a brace there is none.
fn code(text: &str) -> Vec<String> {
    scan(text).0
}

/// `code`, and each string of `text` with the line it begins in (from 0).
fn scan(text: &str) -> (Vec<String>, Vec<(usize, String)>) {
    let c: Vec<char> = text.chars().collect();
    let is = |i: usize, s: &str| s.chars().enumerate().all(|(k, x)| c.get(i + k) == Some(&x));
    let find = |from: usize, s: &str| (from..c.len()).find(|&i| is(i, s)).unwrap_or(c.len());
    let mut out = String::new();
    let mut strings = Vec::new();
    let mut i = 0;
    while i < c.len() {
        if is(i, "//") {
            i = find(i, "\n");
            continue;
        }
        // The quote that ends what begins here, if it is a literal.
        let end = if c[i] == '"' {
            let before = out.trim_end_matches('#');
            if before.ends_with('r') {
                // (Raw: with as many `#` after it as before.)
                find(i + 1, &format!("\"{}", &out[before.len()..]))
            } else {
                let mut k = i + 1;
                while k < c.len() && c[k] != '"' {
                    k += 1 + (c[k] == '\\') as usize;
                }
                k
            }
        } else if is(i, "'\\") {
            find(i + 3, "'")
        } else if c[i] == '\'' && is(i + 2, "'") {
            i + 2
        } else {
            i
        };
        if c[i] == '"' {
            strings.push((out.matches('\n').count(), c[i + 1..end.min(c.len())].iter().collect()));
        }
        out.push(c[i]);
        if end > i {
            out.extend(c.iter().take(end).skip(i + 1).filter(|x| **x == '\n'));
            out.extend(c.get(end));
        }
        i = end + 1;
    }
    (out.lines().map(String::from).collect(), strings)
}

/// Whether only Windows compiles the file: it begins with the mark (what stands
/// before it is other `#![..]`, or was a comment). An inner module that begins so
/// doesn't count: its mark belongs before its `mod`.
fn whole(lines: &[String]) -> bool {
    lines.iter().map(|l| l.trim()).take_while(|l| l.is_empty() || l.starts_with("#![")).any(|l| l == "#![cfg(windows)]")
}

/// What follows the attributes at the start of `line`. (One that goes on in the
/// next line stays: its brackets are counted like any others.)
fn after_attributes(line: &str) -> &str {
    let mut rest = line.trim();
    while rest.starts_with("#[") {
        let mut depth = 0;
        let end = rest.find(|c| {
            depth += (c == '[') as i32 - (c == ']') as i32;
            c == ']' && depth == 0
        });
        let Some(end) = end else { break };
        rest = rest[end + 1..].trim();
    }
    rest
}

const WINDOWS: [&str; 3] = ["#[cfg(windows)]", "#[cfg(all(windows,", "#[cfg(all(test, windows))]"];

/// Which lines only Windows compiles: those of an item, statement, field or
/// element behind a `cfg` that asks for Windows, or all of the file.
fn marked(lines: &[String]) -> Vec<bool> {
    marked_by(lines, &WINDOWS)
}

/// The same for these marks.
fn marked_by(lines: &[String], marks: &[&str]) -> Vec<bool> {
    let mut out = vec![whole(lines); lines.len()];
    let mut i = 0;
    while i < lines.len() {
        if !marks.iter().any(|m| lines[i].trim_start().starts_with(m)) {
            i += 1;
            continue;
        }
        // To the end of what follows, be it on the mark's own line: the `}` or `;` that ends it, or an element's comma.
        let mut depth = 0;
        while i < lines.len() {
            out[i] = true;
            let code = after_attributes(&lines[i]);
            i += 1;
            for c in code.chars() {
                match c {
                    '{' | '(' | '[' => depth += 1,
                    '}' | ')' | ']' => depth -= 1,
                    _ => {}
                }
            }
            if depth < 0 || depth == 0 && code.ends_with(['}', ';', ',']) {
                break;
            }
        }
    }
    out
}

/// Whether `line` names something in one of `modules` (`windows`: the crate,
/// `std::os`' or `sys`'; `wic`), or links a library of the system's own.
fn names(line: &str, modules: &[&str]) -> bool {
    let alone = |c: Option<char>| !c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let module = |m: &str| {
        line.match_indices(m).any(|(at, _)| {
            let (before, after) = (&line[..at], &line[at + m.len()..]);
            alone(before.chars().next_back())
                && (after.starts_with("::") || after.trim_start().starts_with("as ") || alone(after.chars().next()) && before.ends_with("extern crate "))
        })
    };
    // (Ours are static ones, and say so.)
    modules.iter().any(|m| module(m)) || line.contains("#[link(") && !line.contains("kind =")
}

/// The Rust files of the engine under `dir`: (name with `/`, `code`).
fn sources(dir: &str) -> Vec<(String, Vec<String>)> {
    texts(dir).into_iter().map(|(n, t)| (n, code(&t))).collect()
}

/// The same with all that is in them.
fn texts(dir: &str) -> Vec<(String, String)> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    walk(&root.join(dir), &mut files);
    files.sort();
    let name = |p: &PathBuf| p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
    files.iter().map(|p| (name(p), std::fs::read_to_string(p).unwrap())).collect()
}

/// The files that only Windows compiles: they say so themselves, or a marked `mod` line names them.
fn whole_files(all: &[(String, Vec<String>)]) -> Vec<String> {
    let mut out = Vec::new();
    for (name, lines) in all {
        if whole(lines) {
            out.push(name.clone());
        }
        // `a/mod.rs` and `lib.rs` name files beside them, `a/b.rs` files in `a/b`.
        let dir = match name.strip_suffix("mod.rs").or(name.strip_suffix("lib.rs")) {
            Some(dir) => dir.to_string(),
            None => format!("{}/", name.strip_suffix(".rs").unwrap()),
        };
        for (i, (l, m)) in lines.iter().zip(marked(lines)).enumerate() {
            // (One with a `#[path]` lies elsewhere: a test's helper.)
            let m = m && !(i > 0 && lines[i - 1].trim_start().starts_with("#[path"));
            let l = after_attributes(l);
            let l = l.strip_prefix("pub(crate) ").or(l.strip_prefix("pub ")).unwrap_or(l);
            if let (true, Some(n)) = (m, l.strip_prefix("mod ").and_then(|l| l.strip_suffix(';'))) {
                out.push(format!("{dir}{n}.rs"));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The lines of `all` that name something of Windows' outside a mark; `whole`: `whole_files` of the engine.
fn faults(all: &[(String, Vec<String>)], whole: &[String]) -> Vec<String> {
    let modules: Vec<&str> = whole.iter().map(|w| w.rsplit('/').next().unwrap().strip_suffix(".rs").unwrap()).chain(["windows"]).collect();
    let mut out = Vec::new();
    for (name, lines) in all.iter().filter(|(n, _)| !whole.contains(n) && n != "tests/common/job.rs") {
        for (i, (l, _)) in lines.iter().zip(marked(lines)).enumerate().filter(|(_, (l, m))| !m && names(l, &modules)) {
            out.push(format!("{name}:{}: {}", i + 1, l.trim()));
        }
    }
    out
}

#[test]
fn what_is_windows_is_marked() {
    let mut all = sources("src");
    assert!(all.len() > 100, "{} files", all.len());
    let whole = whole_files(&all);
    assert_eq!(whole, ["src/rare/jxr/wic.rs", "src/small/crew.rs", "src/small/mf.rs", "src/small/videotoolbox/made_up.rs", "src/small/wic.rs", "src/sys/views.rs", "src/sys/windows.rs"]);
    all.extend(sources("tests"));
    let out = faults(&all, &whole);
    assert!(out.is_empty(), "outside cfg(windows):\n{}", out.join("\n"));
}

/// The strings of `all` with words of Windows' in them that another system can
/// show: (where, what), but not those of tests.
fn windows_words(all: &[(String, String)], whole: &[String]) -> Vec<String> {
    const WORDS: [&str; 10] = ["windows", "microsoft", "explorer", "drive", "drives", "store", "registry", "taskbar", "pc", "recycle"];
    // Names of file formats, which are the same everywhere.
    const FORMATS: [&str; 2] = ["CUR (Windows pointer)", "ICO (Windows icon)"];
    let mut out = Vec::new();
    for (name, text) in all.iter().filter(|(n, _)| !whole.contains(n) && !n.ends_with("tests.rs")) {
        let (lines, strings) = scan(text);
        let left_out = marked_by(&lines, &[&WINDOWS[..], &["#[cfg(test)]", "#[test]"]].concat());
        for (at, s) in strings {
            let line = &lines[at];
            // (`if cfg!(windows) { .. }` in one line, too.)
            if left_out[at] || line.contains("cfg!(windows)") || FORMATS.contains(&s.as_str()) {
                continue;
            }
            // A sentence for people: names of parts of the system are single words.
            let mut words = s.split(|c: char| !c.is_alphanumeric());
            if s.contains(' ') && words.any(|w| WORDS.contains(&w.to_lowercase().as_str())) {
                out.push(format!("{name}:{}: {s}", at + 1));
            }
        }
    }
    out
}

#[test]
fn no_words_of_windows_on_other_systems() {
    let engine = texts("src");
    let whole = whole_files(&engine.iter().map(|(n, t)| (n.clone(), code(t))).collect::<Vec<_>>());
    let mut all = engine;
    all.extend(texts("../src"));
    // (The viewer's words are its own item's: PHASE6_DESIGN 4.)
    all.extend(texts("../dfv_app/src").into_iter().filter(|(n, _)| !n.contains("/viewer/")));
    all.extend(texts("../dfv_jobs/src"));
    assert!(all.iter().any(|(n, _)| n.ends_with("cmd_convert.rs")) && all.len() > 130, "{} files", all.len());
    let out = windows_words(&all, &whole);
    assert!(out.is_empty(), "shown on Linux and macOS too:\n{}", out.join("\n"));
}

#[test]
fn planted_words_are_found() {
    let text = "#[cfg(windows)]\nconst A: &str = \"its drive\";\n#[cfg(not(windows))]\nconst A: &str = \"its Drive.\"; // \"a drive\"\n\
                const B: &str = if cfg!(windows) { \"Windows codecs\" } else { \"x\" };\nconst C: &str = \"by this driver\";\nf(\"a\", \"in the\nMicrosoft Store\");\n\
                const D: &str = \"ICO (Windows icon)\";\n#[cfg(test)]\nmod tests {\n    const E: &str = \"on this PC\";\n}\ng(r#\"Windows\"s \"x\"#);";
    let found = windows_words(&[("a.rs".into(), text.into()), ("b.rs".into(), text.into()), ("c/tests.rs".into(), text.into())], &["b.rs".into()]);
    assert_eq!(found, ["a.rs:4: its Drive.", "a.rs:7: in the\nMicrosoft Store", "a.rs:14: Windows\"s \"x"]);
}

#[test]
fn the_marks_are_read_right() {
    let left = |text: &str| -> Vec<String> {
        let lines = code(text);
        lines.iter().zip(marked(&lines)).filter(|(_, m)| !m).map(|(l, _)| l.trim().to_string()).collect()
    };
    let text = "a;\n#[cfg(windows)]\nuse b::{\n    c,\n};\nd;\n#[cfg(windows)]\n#[test]\nfn e(f: G) -> H {\n    { i; }\n}\n\
                j;\n#[cfg(windows)]\nif let Some(S { x, .. }) = y {\n    k;\n} else {\n    l;\n}\nvec![\n    #[cfg(windows)]\n    (l, M(n)),\n    o,\n]\n#[cfg(not(windows))]\np;";
    assert_eq!(left(text), ["a;", "d;", "j;", "vec![", "o,", "]", "#[cfg(not(windows))]", "p;"]);
    // The mark and what it marks in one line, and an attribute of two.
    let text = "#[cfg(windows)] fn a() {}\nb;\n#[cfg(windows)] #[allow(c)] use d;\ne;\n#[cfg(windows)] mod f {\n    g;\n}\nh;\n#[cfg(windows)]\n#[i(j,\n    k)]\nfn l() {}\nm;";
    assert_eq!(left(text), ["b;", "e;", "h;", "m;"]);
    // A whole file's mark stands at its top.
    assert_eq!(left("//! a\n#![allow(b)]\n#![cfg(windows)]\nc;"), [""; 0]);
    assert_eq!(left("mod a {\n    #![cfg(windows)]\n    b;\n}\nc;").len(), 5);
    // What stands in a character or a string is no brace and no comment.
    let text = r##"#[cfg(windows)]
        fn c<'d>(e: &'d str) -> bool { e == "http://{\"" || e == r#"{""# || e == "\\" || '{' == '\'' } // {
        f("//", '/'); // g"##;
    assert_eq!(left(text), [r#"f("", '');"#]);
    let is = |line| names(line, &["windows", "wic"]);
    for yes in [
        "use windows::core::GUID;", "std::os::windows::fs", "use windows as w;", "pub use self::windows::*;", "extern crate windows;",
        "if cfg!(windows) { crate::small::wic::decode(d) }", "#[link(name = \"\")]",
    ] {
        assert!(is(yes), "{yes}");
    }
    for no in ["mod windows;", "cfg!(windows)", "by_windows::x", "windows_only::y", "let windows = 1;", "#[link(name = \"\", kind = \"\")]", "#[link_name = \"\"]"] {
        assert!(!is(no), "{no}");
    }
}

/// What a check of the other systems' types might not say: a fifth file of
/// Windows', and names of Windows' beside a mark that is over.
#[test]
fn planted_faults_are_found() {
    let files = |list: &[(&str, &str)]| -> Vec<_> { list.iter().map(|(n, t)| (n.to_string(), code(t))).collect() };
    let engine = files(&[
        ("src/small/mod.rs", "#[cfg(windows)] pub mod wic;\nmod tga;\nif cfg!(windows) { wic::read() }"),
        ("src/small/wic.rs", "use windows::core::GUID;"),
        ("src/small/tga.rs", "//! TGA\n#![cfg(windows)]\nuse windows::core::GUID;"),
        ("src/a.rs", "#[cfg(windows)] use windows::core::GUID;\nuse windows::core::HRESULT;"),
        ("src/b.rs", "mod inner {\n    #![cfg(windows)]\n    extern crate windows;\n}\n#[cfg(windows)] fn c() {}\n#[link(name = \"kernel32\")]\nextern {}"),
    ]);
    let whole = whole_files(&engine);
    assert_eq!(whole, ["src/small/tga.rs", "src/small/wic.rs"]);
    let at: Vec<_> = faults(&engine, &whole).iter().map(|f| f.split(": ").next().unwrap().to_string()).collect();
    assert_eq!(at, ["src/small/mod.rs:3", "src/a.rs:2", "src/b.rs:3", "src/b.rs:6"]);
}
