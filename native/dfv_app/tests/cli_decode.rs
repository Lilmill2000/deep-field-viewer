//! `dfv_app decode --raw`, `info` and `--trace`, run as the exe
//! (PHASE2_DESIGN §7). The texts of the failures are the Python app's,
//! taken from `deep_field_viewer.plain_words` with the working tree's
//! `imaging.py` (the tests_native port in P2-3 checks them against Python
//! itself).

use std::path::{Path, PathBuf};
use std::process::Command;

const APP: &str = env!("CARGO_BIN_EXE_dfv_app");

/// A scratch folder of its own for each test.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dfv-app-cli-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// (exit code, stdout, stderr).
fn run(args: &[&std::ffi::OsStr]) -> (i32, String, String) {
    let out = Command::new(APP).args(args).output().expect("dfv_app runs");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn os(s: &str) -> &std::ffi::OsStr {
    std::ffi::OsStr::new(s)
}

/// A 3 x 2 binary PPM: six distinct pixels.
fn write_ppm(path: &Path) -> Vec<u8> {
    let pixels: Vec<u8> = (0..18).map(|i| (i * 13 + 7) as u8).collect();
    let mut file = b"P6\n3 2\n255\n".to_vec();
    file.extend_from_slice(&pixels);
    std::fs::write(path, file).unwrap();
    pixels
}

/// A value of the one-line JSON `line` (as written, unparsed).
fn field<'a>(line: &'a str, key: &str) -> &'a str {
    let pat = format!("\"{key}\":");
    let at = line.find(&pat).unwrap_or_else(|| panic!("no {key} in {line}")) + pat.len();
    let rest = &line[at..];
    if rest.starts_with('"') {
        let mut end = 1;
        let b = rest.as_bytes();
        while b[end] != b'"' {
            end += if b[end] == b'\\' { 2 } else { 1 };
        }
        &rest[..=end]
    } else {
        let end = rest.find([',', '}']).unwrap();
        &rest[..end]
    }
}

fn last_line(s: &str) -> &str {
    s.trim_end().lines().last().unwrap_or("")
}

#[test]
fn decode_writes_raw_and_json() {
    let dir = scratch("ppm");
    let src = dir.join("small.ppm");
    let pixels = write_ppm(&src);
    let raw = dir.join("out.raw");
    std::fs::write(dir.join("out.icc"), b"stale").unwrap();
    let (code, out, err) = run(&[os("decode"), src.as_os_str(), os("--raw"), raw.as_os_str()]);
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""));
    assert_eq!(std::fs::read(&raw).unwrap(), pixels);
    assert!(!dir.join("out.icc").exists(), "the stale .icc is removed");
    let line = std::fs::read_to_string(dir.join("out.json")).unwrap();
    assert!(line.ends_with('\n') && line.lines().count() == 1);
    assert!(line.starts_with(
        "{\"width\":3,\"height\":2,\"how\":\"PPM via Pillow\",\"warning\":null,\"icc\":null,\"ppi\":null,\"bits\":8,\"grey\":false,\"turn\":1,\"error\":null,\"kind\":\"pnm\",\"load_ms\":"
    ), "{line}");
    let names: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into()).collect();
    assert!(!names.iter().any(|n| n.ends_with(".part")), "{names:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn decode_trace_is_the_last_line() {
    let dir = scratch("trace");
    let src = dir.join("small.ppm");
    write_ppm(&src);
    let raw = dir.join("t.raw");
    let (code, out, _) = run(&[os("decode"), os("--trace"), src.as_os_str(), os("--raw"), raw.as_os_str()]);
    assert_eq!(code, 0);
    assert_eq!(out.lines().count(), 1);
    let line = last_line(&out);
    assert!(line.starts_with("{\"cmd\":\"decode\",\"exit\":0,"), "{line}");
    for key in ["open_ms", "load_ms", "total_ms", "cpu_s", "peak_ws_mb"] {
        assert_ne!(field(line, key), "null", "{key}");
    }
    // (The others don't tell them.)
    if cfg!(windows) {
        assert!(field(line, "start_ms") != "null" && field(line, "peak_private_mb") != "null", "{line}");
    }
    assert_eq!(field(line, "bytes"), "18");
    assert_eq!(field(line, "wait_ms"), "null");
    // Also on failure, with the code.
    let (code, out, _) = run(&[os("decode"), dir.join("nothing.jpg").as_os_str(), os("--raw"), raw.as_os_str(), os("--trace")]);
    assert_eq!(code, 1);
    assert!(last_line(&out).starts_with("{\"cmd\":\"decode\",\"exit\":1,"));
    let (code, out, _) = run(&[os("info"), src.as_os_str(), os("--trace")]);
    assert_eq!(code, 0);
    assert!(last_line(&out).starts_with("{\"cmd\":\"info\",\"exit\":0,"));
    assert_eq!(out.lines().count(), 7);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The error JSON and stderr for `src`, decoded to a fresh `.raw` that had
/// stale contents.
fn decode_error(dir: &Path, src: &Path) -> (i32, String, String) {
    let raw = dir.join("e.raw");
    std::fs::write(&raw, b"stale").unwrap();
    let (code, _, err) = run(&[os("decode"), src.as_os_str(), os("--raw"), raw.as_os_str()]);
    assert!(!raw.exists(), "a stale .raw is removed and nothing written");
    let line = std::fs::read_to_string(dir.join("e.json")).unwrap();
    (code, line, err)
}

#[test]
fn decode_errors_have_the_apps_words() {
    let dir = scratch("errors");
    let missing = dir.join("missing.jpg");
    let (code, line, err) = decode_error(&dir, &missing);
    let disk = if cfg!(windows) { "drive" } else { "disk" };
    let text = format!("Can't open missing.jpg:\nThis file is no longer there. It may have been moved, renamed or deleted, or its {disk} unplugged.");
    assert_eq!(code, 1);
    assert_eq!(err, format!("{text}\n"));
    assert_eq!(field(&line, "text"), format!("\"{}\"", text.replace('\n', "\\n")));
    assert_eq!(field(&line, "doing"), "\"open\"");
    assert_eq!(field(&line, "needs_fallback"), "false");
    assert_eq!(field(&line, "error_kind"), "\"FileNotFoundError\"");

    let empty = dir.join("empty.png");
    std::fs::write(&empty, b"").unwrap();
    let (code, line, _) = decode_error(&dir, &empty);
    assert_eq!(code, 1);
    assert_eq!(
        field(&line, "text"),
        "\"Can't open empty.png:\\nThis file is empty (0 bytes): there is no picture in it. It was probably not saved or copied completely, so get a fresh copy.\""
    );

    let folder = dir.join("folder.jpg");
    std::fs::create_dir(&folder).unwrap();
    let (code, line, _) = decode_error(&dir, &folder);
    assert_eq!(code, 1);
    assert_eq!(field(&line, "text"), "\"Can't open folder.jpg:\\nThis is a folder, not a picture.\"");

    // Junk: no reader here knows it, so the window's fallback is left to
    // try (exit 3), and the words are still the app's.
    let junk = dir.join("junk.jpg");
    std::fs::write(&junk, (0..5000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect::<Vec<u8>>()).unwrap();
    let (code, line, err) = decode_error(&dir, &junk);
    assert_eq!(code, 3);
    assert_eq!(field(&line, "needs_fallback"), "true");
    assert_eq!(
        field(&line, "text"),
        "\"Can't open junk.jpg:\\nThis file isn't a picture this viewer can read: its contents don't match any picture format it knows, whatever the file's name says.\""
    );
    assert!(err.starts_with("Not yet: this tool can't read junk.jpg yet. Deep Field Viewer's window can.\n("), "{err}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn decode_never_writes_over_the_picture() {
    let dir = scratch("self");
    for name in ["self.raw", "self.json", "self.icc"] {
        let src = dir.join(name);
        let pixels = write_ppm(&src);
        let before = std::fs::read(&src).unwrap();
        let (code, out, err) = run(&[os("decode"), src.as_os_str(), os("--raw"), dir.join("self.raw").as_os_str()]);
        assert_eq!(code, 2, "{name}");
        assert_eq!(out, "");
        assert_eq!(err, "dfv_app: decode --raw would write over the picture itself. See dfv_app --help.\n");
        assert_eq!(std::fs::read(&src).unwrap(), before, "{name}");
        assert!(before.ends_with(&pixels));
        std::fs::remove_file(&src).unwrap();
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn decode_raw_named_like_its_side_files_is_refused() {
    let dir = scratch("sidename");
    let src = dir.join("small.ppm");
    write_ppm(&src);
    for name in ["x.json", "y.ICC", "z.Json"] {
        let raw = dir.join(name);
        std::fs::write(&raw, b"keep").unwrap();
        let (code, out, err) = run(&[os("decode"), src.as_os_str(), os("--raw"), raw.as_os_str()]);
        assert_eq!(code, 2, "{name}");
        assert_eq!(out, "");
        assert_eq!(
            err,
            "dfv_app: decode --raw needs a name that doesn't end in .json or .icc (those are written beside it). See dfv_app --help.\n"
        );
        assert_eq!(std::fs::read(&raw).unwrap(), b"keep", "{name} untouched");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn decode_into_a_missing_folder_says_so() {
    let dir = scratch("nofolder");
    let src = dir.join("small.ppm");
    write_ppm(&src);
    let raw = dir.join("no").join("x.raw");
    let (code, _, err) = run(&[os("decode"), src.as_os_str(), os("--raw"), raw.as_os_str()]);
    assert_eq!(code, 1);
    assert!(err.starts_with("Couldn't save x.raw:\n"), "{err}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn info_plain_and_json() {
    let dir = scratch("info");
    let src = dir.join("small.ppm");
    write_ppm(&src);
    let (code, out, err) = run(&[os("info"), src.as_os_str()]);
    assert_eq!((code, err.as_str()), (0, ""));
    assert_eq!(
        out,
        "small.ppm\nPPM, 3 x 2 px, 8-bit colour\nresolution: not recorded\ncolour profile: none\norientation: as stored\nread by: PPM via Pillow\n"
    );
    let (code, out, _) = run(&[os("info"), os("--json"), src.as_os_str()]);
    assert_eq!(code, 0);
    let line = last_line(&out);
    assert_eq!(field(line, "kind"), "\"pnm\"");
    assert!(line.ends_with(
        ",\"kind\":\"pnm\",\"width\":3,\"height\":2,\"bits\":8,\"grey\":false,\"ppi\":null,\"icc_len\":null,\"profile\":null,\"turn\":1,\"how\":\"PPM via Pillow\",\"streamable\":false}"
    ), "{line}");
    let (code, out, err) = run(&[os("info"), os("--json"), dir.join("gone.png").as_os_str()]);
    assert_eq!(code, 1);
    assert!(err.starts_with("Can't open gone.png:\n"));
    assert_eq!(field(last_line(&out), "doing"), "\"open\"");
    std::fs::remove_dir_all(&dir).unwrap();
}
