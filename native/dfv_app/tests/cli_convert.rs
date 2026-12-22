//! `dfv_app convert` with the switches 1.1.0 didn't have (PHASE6_DESIGN 5.2
//! and 6), and `formats`, run as the exe: what a save does already, what
//! answers "not yet", and the program's name in its help.

use std::path::{Path, PathBuf};
use std::process::Command;

const APP: &str = env!("CARGO_BIN_EXE_dfv_app");

/// A scratch folder of its own for each test, with a 3 x 2 picture in it.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dfv-app-convert-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut ppm = b"P6\n3 2\n255\n".to_vec();
    ppm.extend((0..18).map(|i| (i * 13 + 7) as u8));
    std::fs::write(dir.join("a.ppm"), ppm).unwrap();
    dir
}

/// (exit code, stdout, stderr) of `app` run in `dir`. Never the viewer: that
/// takes at most one argument, and not a command or an option.
fn run(app: &Path, dir: &Path, args: &[&str]) -> (i32, String, String) {
    assert!(args.len() > 1 || ["--help", "formats"].contains(&args[0]));
    let mut run = Command::new(app);
    run.args(args).current_dir(dir);
    let mut out = run.output();
    // Linux runs no program that is open for writing: a copy just made still
    // is in what another test starts at that moment, until its own program runs.
    for _ in 0..100 {
        if !matches!(&out, Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        out = run.output();
    }
    let out = out.expect("dfv_app runs");
    (out.status.code().unwrap_or(-1), String::from_utf8(out.stdout).unwrap(), String::from_utf8(out.stderr).unwrap())
}

/// The file that `convert a.ppm` or another picture makes with these options.
fn converted(dir: &Path, from: &str, to: &str, options: &[&str]) -> Vec<u8> {
    let (code, _, err) = run(Path::new(APP), dir, &[&["convert", from, to], options].concat());
    assert_eq!((code, err.as_str()), (0, ""), "{options:?}");
    std::fs::read(dir.join(to)).unwrap()
}

#[test]
fn the_first_page_with_eight_bits_is_what_a_save_writes() {
    let dir = scratch("plain");
    let plain = converted(&dir, "a.ppm", "plain.png", &[]);
    assert!(plain == converted(&dir, "a.ppm", "asked.png", &["--page", "1", "--depth", "8"]));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Holds now because a save takes no details along at all, and must go on
/// holding once it does (item M2).
#[test]
fn what_is_to_be_removed_is_not_in_the_file() {
    let dir = scratch("remove");
    let jpeg = converted(&dir, "a.ppm", "plain.jpg", &[]);
    // EXIF with one GPS tag, the date (0x1D), put in after the JPEG's start.
    let stamp = b"2001:02:03\0";
    let mut exif = b"Exif\0\0II*\0\x08\0\0\0".to_vec();
    exif.extend(b"\x01\0\x25\x88\x04\0\x01\0\0\0\x1a\0\0\0\0\0\0\0"); // IFD0: the GPS IFD is at 26
    exif.extend(b"\x01\0\x1d\0\x02\0\x0b\0\0\0\x2c\0\0\0\0\0\0\0"); // the GPS IFD: 11 letters at 44
    exif.extend(stamp);
    let mut with = jpeg[..2].to_vec();
    with.extend([0xFF, 0xE1, 0, exif.len() as u8 + 2]);
    with.extend(&exif);
    with.extend(&jpeg[2..]);
    std::fs::write(dir.join("gps.jpg"), &with).unwrap();
    let has = |file: &[u8], what: &[u8]| file.windows(what.len()).any(|w| w == what);
    assert!(has(&with, stamp));
    for to in ["out.jpg", "out.png", "out.tif"] {
        for option in ["--remove-location", "--remove-details"] {
            let file = converted(&dir, "gps.jpg", to, &[option]);
            assert!(!has(&file, stamp), "{to} {option}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn what_is_not_built_yet_says_so_and_writes_nothing() {
    let dir = scratch("later");
    for (args, what) in [
        (&["convert", "a.ppm", "b.png", "--page", "2"][..], "save a page after the first"),
        (&["convert", "a.ppm", "b.png", "--raw", "preview"], "save the camera's own JPEG of a RAW"),
        (&["formats"], "list the formats"),
        (&["formats", "--json"], "list the formats"),
    ] {
        let want = (3, String::new(), format!("Not yet: this tool can't {what} yet.\n"));
        assert_eq!(run(Path::new(APP), &dir, args), want, "{args:?}");
    }
    let (code, _, err) = run(Path::new(APP), &dir, &["convert", "a.ppm", "b.webp", "--test-webp-refuse"]);
    assert!(code == 3 || code == 1, "{code} {err}"); // (1, the encoder's giving up, from P5-10 on)
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_program_calls_itself_by_its_files_name() {
    let dir = scratch("name");
    let renamed = dir.join(format!("Deep Field Viewer{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(APP, &renamed).unwrap();
    let (code, out, err) = run(&renamed, &dir, &["--help"]);
    assert_eq!((code, err.as_str()), (0, ""));
    assert!(out.contains("\n  \"Deep Field Viewer\" convert <in> <out> ") && !out.contains("dfv_app"), "{out}");
    let (code, _, err) = run(&renamed, &dir, &["info", "--bogus"]);
    let want = "\"Deep Field Viewer\": unknown option '--bogus'. See \"Deep Field Viewer\" --help.\n";
    assert_eq!((code, err.as_str()), (2, want));
    std::fs::remove_dir_all(&dir).unwrap();
}
