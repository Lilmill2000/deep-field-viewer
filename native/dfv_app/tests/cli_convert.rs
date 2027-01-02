//! `dfv_app convert` with the switches 1.1.0 didn't have (PHASE6_DESIGN 5.2
//! and 6), run as the exe: what a save does already, what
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
    assert!(args.len() > 1 || args == ["--help"]);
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

/// (All kinds of pictures and formats: tests_native/test_details.py.)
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
        assert!(has(&converted(&dir, "gps.jpg", to, &["--keep-location"]), stamp), "{to}");
    }
    // A batch says what it left out, for a person and for a program.
    let many = |more: &[&str]| {
        let c = Command::new(env!("CARGO_BIN_EXE_dfv_app")).args(["convert", "gps.jpg", "--to", "bmp", "--out", "o", "--keep-location"]).args(more).current_dir(&dir).output().unwrap();
        assert!(c.status.success());
        [c.stdout, c.stderr].map(|b| String::from_utf8(b).unwrap())
    };
    let said = "BMP has no place for the picture's EXIF details: they were left out.";
    let [out, err] = many(&["--json"]);
    assert!(out.contains(&format!("\"lost\":[\"{said}\"]")) && err.is_empty(), "{out}{err}");
    assert!(many(&[])[1].contains(said));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn what_is_not_built_yet_says_so_and_writes_nothing() {
    let dir = scratch("later");
    let (code, _, err) = run(Path::new(APP), &dir, &["convert", "a.ppm", "b.webp", "--test-webp-refuse"]);
    assert!(code == 3 || code == 1, "{code} {err}"); // (1, the encoder's giving up, from P5-10 on)
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An icon holds the picture at 256 pixels a side at most, on squares.
#[test]
fn an_icon_has_the_size_that_is_told() {
    let dir = scratch("icon");
    for (size, side) in [("900x600", 256), ("30x20", 30)] {
        let (code, out, err) = run(Path::new(APP), &dir, &["convert", "a.ppm", "a.ico", "--size", size]);
        assert_eq!((code, err.as_str()), (0, ""));
        assert!(out.contains(&format!("  {side} \u{d7} {side} px  ")), "{out}");
        // (The first of its directory; 256 is written as 0.)
        assert_eq!(std::fs::read(dir.join("a.ico")).unwrap()[6..8], [side as u8; 2]);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A crop of a drawing (SVG) at a larger size is drawn at that size, as the
/// same place of the whole drawn as much larger.
#[test]
fn a_crop_of_a_drawing_is_drawn_at_the_size_asked_for() {
    let dir = scratch("drawing");
    // (On a ground: of what can be seen through a PPM would say that it is lost.)
    let shapes = "<path d=\"M0 0h40v30h-40z\" fill=\"#fff\"/><circle cx=\"20\" cy=\"15\" r=\"9.5\" fill=\"#b30\"/><path d=\"M3 4l31 22\" stroke=\"#123\" stroke-width=\"1.5\"/>";
    std::fs::write(dir.join("d.svg"), format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"40\" height=\"30\">{shapes}</svg>")).unwrap();
    let part = converted(&dir, "d.svg", "part.ppm", &["--crop", "10,5,20,16", "--size", "320x256"]);
    converted(&dir, "d.svg", "whole.png", &["--size", "640x480"]);
    let there = converted(&dir, "whole.png", "cut.ppm", &["--crop", "160,80,320,256"]);
    // (Some pixels on an edge differ: the place of a part is a number of 32 bits. Pixels made
    // larger differed in 62,757 samples.)
    let apart = part.iter().zip(&there).filter(|(a, b)| a.abs_diff(**b) > 8).count();
    assert!(part.len() == there.len() && apart < 300, "{apart} of {}", part.len());
    // Turned and beyond the edges: as sharp, by way of the whole.
    let turned = converted(&dir, "d.svg", "turned.ppm", &["--crop", "-5,5,20,16", "--angle", "20", "--size", "320x256"]);
    assert!(turned == converted(&dir, "whole.png", "there.ppm", &["--crop", "-80,80,320,256", "--angle", "20"]));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Width and height of a PNG.
fn size_of(png: &[u8]) -> (u32, u32) {
    let side = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
    (side(16), side(20))
}

/// `--fit` and `--cover` only make smaller, and come to the same file as the size they stand for.
#[test]
fn a_picture_is_made_to_fit_a_box_or_to_fill_it() {
    let dir = scratch("fit");
    let mut ppm = b"P6\n300 200\n255\n".to_vec();
    ppm.extend((0..180_000u32).map(|i| (i / 900 + i % 3 * 20) as u8));
    std::fs::write(dir.join("p.ppm"), ppm).unwrap();
    for (options, size) in [
        (&["--fit", "90x90"][..], (90, 60)),
        (&["--fit", "90"], (90, 60)),
        (&["--fit", "900x50"], (75, 50)),
        (&["--fit", "4000"], (300, 200)),
        (&["--cover", "90"], (90, 90)),
        (&["--cover", "60x120"], (60, 120)),
        (&["--cover", "400x100"], (300, 100)),
        (&["--crop", "10,10,80,40", "--fit", "40"], (40, 20)),
    ] {
        assert_eq!(size_of(&converted(&dir, "p.ppm", "out.png", options)), size, "{options:?}");
    }
    assert!(converted(&dir, "p.ppm", "a.png", &["--fit", "90"]) == converted(&dir, "p.ppm", "b.png", &["--size", "90x60"]));
    // (The middle: 50 of its 300 pixels are cut off on either side.)
    assert!(converted(&dir, "p.ppm", "a.png", &["--cover", "90"]) == converted(&dir, "p.ppm", "b.png", &["--crop", "50,0,200,200", "--size", "90x90"]));
    // Each of many has a size of its own.
    let (code, _, err) = run(Path::new(APP), &dir, &["convert", "p.ppm", "a.ppm", "--to", "png", "--out", "o", "--fit", "30"]);
    assert_eq!(code, 0, "{err}");
    for (name, size) in [("p.png", (30, 20)), ("a.png", (3, 2))] {
        assert_eq!(size_of(&std::fs::read(dir.join("o").join(name)).unwrap()), size, "{name}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// What a file manager runs (packaging/linux/dfv.thumbnailer): one small picture of 8 bits,
/// also of an animation.
#[test]
fn a_file_managers_thumbnail() {
    let dir = scratch("thumbnailer");
    let entry = include_str!("../../../packaging/linux/dfv.thumbnailer");
    let exec = entry.lines().find_map(|l| l.strip_prefix("Exec=dfv ")).unwrap();
    let asked = |input: &str, output: &str| exec.split(' ').map(|a| a.replace("%i", input).replace("%o", output).replace("%s", "128")).collect::<Vec<_>>();
    // An animation of two pictures, and 16 bits a channel.
    let gif = [
        &b"GIF89a\x02\0\x01\0\x80\0\0\0\0\0\xff\xff\xff"[..],
        b"\x21\xff\x0bNETSCAPE2.0\x03\x01\0\0\0",
        b"\x21\xf9\x04\0\x0a\0\0\0\x2c\0\0\0\0\x02\0\x01\0\0\x02\x02\x44\x0a\0",
        b"\x21\xf9\x04\0\x0a\0\0\0\x2c\0\0\0\0\x02\0\x01\0\0\x02\x02\x0c\x0a\0",
        b"\x3b",
    ];
    std::fs::write(dir.join("moving.gif"), gif.concat()).unwrap();
    let mut deep = b"P6\n200 100\n65535\n".to_vec();
    deep.extend((0..120_000u32).map(|i| (i % 251) as u8));
    std::fs::write(dir.join("deep.ppm"), deep).unwrap();
    for (input, size) in [("moving.gif", (2, 1)), ("deep.ppm", (128, 64)), ("a.ppm", (3, 2))] {
        // (The name of the output says nothing of its format.)
        let args = asked(input, "small");
        let (code, _, err) = run(Path::new(APP), &dir, &args.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!((code, err.as_str()), (0, ""), "{input}");
        let png = std::fs::read(dir.join("small")).unwrap();
        assert_eq!((size_of(&png), png[24]), (size, 8), "{input}");
        for chunk in [&b"acTL"[..], b"eXIf"] {
            assert!(!png.windows(4).any(|w| w == chunk), "{input}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Every switch does what it says, or is refused for a format that has no such thing.
#[test]
fn a_switch_is_used_or_refused_in_words() {
    let dir = scratch("switches");
    for (to, switches, words) in [
        ("b.png", &["--quality", "90"][..], "PNG has no quality to choose"),
        ("b.jpg", &["--lossless"], "JPEG can't be saved without loss"),
        ("b.gif", &["--lossless"], "GIF can't be saved without loss: it has only 256 colours"),
        ("b.png", &["--subsampling", "420"], "--subsampling is for JPEG only"),
        ("b.qoi", &["--ppi", "300"], "QOI can't hold a resolution (PPI)"),
        ("b.png", &["--angle", "90"], "--angle needs --crop or --box"),
    ] {
        let args = [&["convert", "a.ppm", to], switches].concat();
        assert_eq!(run(Path::new(APP), &dir, &args), (2, String::new(), format!("dfv_app: {words}. See dfv_app --help.\n")), "{args:?}");
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    // (A page that isn't there, and the first, which is.)
    let (code, _, err) = run(Path::new(APP), &dir, &["convert", "a.ppm", "b.png", "--page", "2"]);
    assert!(code == 1 && err.contains("This file has no page 2"), "{code} {err}");
    for switches in [&["--raw", "preview"][..], &["--ppi", "300"], &["--lossless"]] {
        let args = [&["convert", "a.ppm", "b.png"], switches].concat();
        let (code, _, err) = run(Path::new(APP), &dir, &args);
        assert_eq!((code, err.as_str()), (0, ""), "{args:?}");
    }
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
    // (Windows on Arm translates a program, and keeps it open for a while after
    // it has ended.)
    let gone = |_| std::fs::remove_dir_all(&dir).map_err(|_| std::thread::sleep(std::time::Duration::from_millis(100))).is_ok();
    let _ = (0..50).any(gone);
}
