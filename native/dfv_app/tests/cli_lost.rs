//! `dfv_app convert` of files whose drive goes away while they are read (P6-S6, on
//! Windows), run as the exe: each ends in words, and the others are saved. (Pages of
//! the program's own views are made unreadable: `dfv_engine::drives::pretend`.)
#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn convert(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_dfv_app"));
    let out = c.arg("convert").args(args).current_dir(dir).env("DFV_SIM_DRIVES", "1").stdin(Stdio::null()).output().expect("dfv_app runs");
    (out.status.code().unwrap_or(-1), String::from_utf8(out.stdout).unwrap(), String::from_utf8(out.stderr).unwrap())
}

const KINDS: [&str; 7] = ["jpg", "png", "tif", "webp", "jp2", "gif", "jpeg"];

/// A photograph-like picture as each of `KINDS`, in `dir/sound`. (The .jpeg is a
/// 12-bit one, which libjpeg-turbo reads.)
fn pictures(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dfv-app-lost-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sound")).unwrap();
    let (w, h) = (900usize, 700usize);
    let mut data = format!("P6\n{w} {h}\n255\n").into_bytes();
    data.extend((0..w * h * 3).map(|i| ((i / 3 % w / 3 + i / 3 / w * 2 + i % 3 * 40) ^ (i * 7919 / 11 % 23)) as u8));
    std::fs::write(dir.join("p.ppm"), data).unwrap();
    let deep = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures/jpeg_12bit.jpg");
    std::fs::copy(deep, dir.join("sound/jpeg.jpeg")).expect("run make.py first");
    for ext in &KINDS[..6] {
        assert_eq!(convert(&dir, &["p.ppm", &format!("sound/{ext}.{ext}")]).0, 0, "{ext}");
    }
    dir
}

fn put(dir: &Path, folder: &str, ext: &str, name: &str) {
    std::fs::create_dir_all(dir.join(folder)).unwrap();
    std::fs::copy(dir.join(format!("sound/{ext}.{ext}")), dir.join(folder).join(name)).unwrap();
}

const WORDS: &str = "its drive or network folder went away meanwhile";

/// One lost file of each kind among sound ones, mapped and read: they are named, with
/// the words, and every other picture is saved as it is without them.
#[test]
fn the_rest_of_a_batch() {
    let dir = pictures("batch");
    for road in ["in", "stick"] {
        let (mut lost, mut sound) = (Vec::new(), Vec::new());
        for (i, ext) in KINDS.iter().enumerate() {
            put(&dir, &format!("{road}/lost8192"), ext, &format!("bad{i}.{ext}"));
            put(&dir, &format!("{road}/a"), ext, &format!("a{i}.{ext}"));
            put(&dir, &format!("{road}/z"), ext, &format!("z{i}.{ext}"));
            lost.push(format!("bad{i}.{ext}"));
            sound.push((format!("a{i}"), ext));
            sound.push((format!("z{i}"), ext));
        }
        let to = format!("out_{road}");
        let (code, out, err) = convert(&dir, &[road, "--recurse", "--to", "bmp", "--out", &to]);
        assert_eq!(code, 1, "{out}{err}");
        assert!(out.starts_with("Saved 14 pictures in ") && out.contains("7 pictures couldn't be saved"), "{out}{err}");
        for bad in &lost {
            assert_eq!(err.matches(&format!("{bad}\n  ")).count(), 1, "{bad} in {err}");
        }
        assert_eq!(err.matches(WORDS).count(), 7, "{err}");
        assert!(!err.contains("damaged"), "{err}");
        for (name, ext) in sound {
            assert_eq!(convert(&dir, &[&format!("sound/{ext}.{ext}"), "one.bmp"]).0, 0);
            let made = dir.join(&to).join(&name[..1]).join(format!("{name}.bmp"));
            let made = if made.exists() { made } else { dir.join(&to).join(format!("{name}.bmp")) };
            assert!(std::fs::read(&made).unwrap() == std::fs::read(dir.join("one.bmp")).unwrap(), "{name} of {ext}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A film from a stick is saved with all its frames, as from the disk; and one whose
/// drive goes in the middle ends in words, without a file.
#[test]
fn a_film() {
    let dir = pictures("film");
    let film = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures/moving_noise.gif");
    for folder in ["sound", "stick", "lost8192", "stick/lost8192"] {
        std::fs::create_dir_all(dir.join(folder)).unwrap();
        std::fs::copy(&film, dir.join(folder).join("film.gif")).expect("run make.py first");
    }
    for to in ["webp", "png", "gif"] {
        let saved = |from: &str| {
            let (code, out, err) = convert(&dir, &[&format!("{from}/film.gif"), &format!("{to}.{to}")]);
            assert_eq!(code, 0, "{from} to {to}: {out}{err}");
            let bytes = std::fs::read(dir.join(format!("{to}.{to}"))).unwrap();
            std::fs::remove_file(dir.join(format!("{to}.{to}"))).unwrap();
            bytes
        };
        assert!(saved("sound") == saved("stick"), "{to}");
        for lost in ["lost8192", "stick/lost8192"] {
            let (code, out, err) = convert(&dir, &[&format!("{lost}/film.gif"), &format!("{to}.{to}")]);
            assert!(code == 1 && err.contains(WORDS) && !dir.join(format!("{to}.{to}")).exists(), "{lost} to {to}: {code} {out}{err}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The pixels are sound, and what comes after them in the file, its details, can't be read:
/// the words, and no file. Saved over itself the picture stays as it is, details and all.
#[test]
fn details_that_go() {
    let dir = std::env::temp_dir().join(format!("dfv-app-lost-{}-details", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (w, h) = (300u32, 200u32);
    // (On a page of its own.)
    let after = (200 + w * h * 3).next_multiple_of(4096);
    let xmp = "<?xpacket begin='' id='W5M0MpCehiHzreSzNTczkc9d'?><x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF \
        xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'><rdf:Description rdf:about='' xmlns:dc='http://purl.org/dc/elements/1.1/' \
        dc:source='here'/></rdf:RDF></x:xmpmeta><?xpacket end='w'?>";
    let make = |with_xmp: bool| {
        let mut tags = vec![
            (256u16, 4u16, 1u32, w), (257, 4, 1, h), (258, 3, 3, 192), (259, 3, 1, 1), (262, 3, 1, 2), (271, 2, 12, after),
            (273, 4, 1, 200), (277, 3, 1, 3), (278, 4, 1, h), (279, 4, 1, w * h * 3), (306, 2, 20, after + 12),
        ];
        if with_xmp {
            tags = tags.into_iter().filter(|t| !matches!(t.0, 271 | 306)).chain([(700, 1, xmp.len() as u32, after)]).collect();
        }
        let mut t = [&b"II*\0\x08\0\0\0"[..], &(tags.len() as u16).to_le_bytes()].concat();
        for (id, kind, n, v) in tags {
            t.extend([&id.to_le_bytes()[..], &kind.to_le_bytes(), &n.to_le_bytes(), &v.to_le_bytes()].concat());
        }
        t.resize(192, 0);
        t.extend([8, 0, 8, 0, 8, 0, 0, 0]);
        t.extend((0..w * h * 3).map(|i| (i % 251) as u8));
        t.resize(after as usize, 0);
        t.extend(if with_xmp { xmp.as_bytes() } else { b"CameraMaker\x002020:01:02 03:04:05\0" });
        t
    };
    for with_xmp in [false, true] {
        let tif = make(with_xmp);
        let mark: &[u8] = if with_xmp { b"dc:source" } else { b"CameraMaker" };
        let has = |file: &Path| std::fs::read(file).unwrap().windows(mark.len()).any(|w| w == mark);
        for road in ["sound".to_string(), format!("lost{after}"), format!("stick/lost{after}")] {
            std::fs::create_dir_all(dir.join(&road)).unwrap();
            let from = format!("{road}/a.tif");
            std::fs::write(dir.join(&from), &tif).unwrap();
            for to in ["e.tif", "e.jpg", "e.png", &from] {
                let (code, out, err) = convert(&dir, &[&from, to]);
                if road == "sound" {
                    assert!(code == 0 && (to == "e.png" || has(&dir.join(to))), "{from} to {to}: {out}{err}");
                    continue;
                }
                assert!(code == 1 && err.contains(WORDS), "{from} to {to}: {code} {out}{err}");
                assert!(to == from || !dir.join(to).exists(), "{to}");
                assert!(std::fs::read(dir.join(&from)).unwrap() == tif, "{from} to {to}");
            }
            for made in ["e.tif", "e.jpg", "e.png"] {
                let _ = std::fs::remove_file(dir.join(made));
            }
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Alone: the words, 1, and no file; and to a file that is there already, which stays.
#[test]
fn one_by_one() {
    let dir = pictures("one");
    for ext in KINDS {
        for road in ["lost4096", "stick/lost4096"] {
            put(&dir, road, ext, &format!("x.{ext}"));
            let from = format!("{road}/x.{ext}");
            std::fs::write(dir.join("there.png"), b"mine").unwrap();
            for to in ["new.png", "there.png"] {
                let (code, out, err) = convert(&dir, &[&from, to]);
                assert!(code == 1 && err.contains(WORDS), "{from}: {code} {out}{err}");
            }
            assert!(!dir.join("new.png").exists() && std::fs::read(dir.join("there.png")).unwrap() == b"mine");
        }
        // From a stick that stays, and too big for the memory told: as from the disk.
        put(&dir, "stick", ext, &format!("y.{ext}"));
        for more in [&[][..], &["--test-ram", "3000000"]] {
            let saved = |from: &str, to: &str| {
                let (code, out, err) = convert(&dir, &[&[from, to][..], more].concat());
                assert_eq!(code, 0, "{from}: {out}{err}");
                std::fs::read(dir.join(to)).unwrap()
            };
            assert!(saved(&format!("sound/{ext}.{ext}"), "a.png") == saved(&format!("stick/y.{ext}"), "b.png"), "{ext} {more:?}");
            std::fs::remove_file(dir.join("a.png")).unwrap();
            std::fs::remove_file(dir.join("b.png")).unwrap();
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
