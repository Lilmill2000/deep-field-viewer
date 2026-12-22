//! `dfv_app convert` of many files (PHASE6_DESIGN 6.5), run as the exe.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const APP: &str = env!("CARGO_BIN_EXE_dfv_app");

/// A scratch folder of its own for each test.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dfv-app-batch-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A picture of `w` x `h` pixels, another for each `seed`.
fn picture(path: &Path, w: usize, h: usize, seed: usize) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut data = format!("P6\n{w} {h}\n255\n").into_bytes();
    data.extend((0..w * h * 3).map(|i| ((i / 3 % w / 3 + i / 3 / w * 2 + i % 3 * 40) ^ (i * (seed + 7) / 11 % 5)) as u8));
    std::fs::write(path, data).unwrap();
}

/// `dfv_app convert` in `dir`. Never the viewer: that takes at most one argument.
fn convert(dir: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(APP);
    c.arg("convert").args(args).current_dir(dir).stdin(Stdio::null());
    c
}

fn run(dir: &Path, args: &[&str]) -> (i32, String, String) {
    said(convert(dir, args).output().expect("dfv_app runs"))
}

fn said(out: Output) -> (i32, String, String) {
    (out.status.code().unwrap_or(-1), String::from_utf8(out.stdout).unwrap(), String::from_utf8(out.stderr).unwrap())
}

/// The files below `dir`, sorted.
fn below(dir: &Path) -> Vec<String> {
    let mut names = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            if e.file_type().unwrap().is_dir() {
                dirs.push(e.path());
            } else {
                names.push(e.path().strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/"));
            }
        }
    }
    names.sort();
    names
}

/// 40 pictures of several kinds and sizes in `dir/in`, three of them bad.
fn forty(dir: &Path) {
    let kinds = [("jpg", 0), ("ppm", 0), ("png", 0), ("tif", 0)];
    for (ext, _) in kinds {
        for (i, (w, h)) in [(300, 200), (64, 64), (1, 1), (640, 480)].into_iter().enumerate() {
            let ppm = dir.join("p.ppm");
            picture(&ppm, w, h, i);
            let to = dir.join(format!("{ext}{i}.{ext}"));
            if ext == "ppm" {
                std::fs::rename(&ppm, &to).unwrap();
            } else {
                assert_eq!(run(dir, &["p.ppm", to.to_str().unwrap()]).0, 0);
            }
        }
    }
    std::fs::create_dir_all(dir.join("in")).unwrap();
    for n in 0..37 {
        let (ext, _) = kinds[n % 4];
        std::fs::copy(dir.join(format!("{ext}{}.{ext}", n / 4 % 4)), dir.join(format!("in/IMG_{n}.{ext}"))).unwrap();
    }
    std::fs::write(dir.join("in/bad1.jpg"), b"").unwrap();
    std::fs::write(dir.join("in/bad2.png"), b"not a picture at all").unwrap();
    let whole = std::fs::read(dir.join("in/IMG_0.jpg")).unwrap();
    std::fs::write(dir.join("in/bad3.jpg"), &whole[..200]).unwrap();
}

#[test]
fn forty_with_three_bad_ones() {
    let dir = scratch("forty");
    forty(&dir);
    for (to, ext, options) in [("png", "png", &[][..]), ("jpeg", "jpg", &["--test-ram", "20000000", "--quality", "80"]), ("tiff", "tif", &["--test-workers", "3"])] {
        let args = [&["in", "--to", to, "--out", to][..], options].concat();
        let (code, out, err) = run(&dir, &args);
        assert_eq!(code, 1, "{out}{err}");
        assert!(out.starts_with(&format!("Saved 37 pictures in {to}  \u{b7}  ")), "{out}");
        assert!(out.ends_with("3 pictures couldn't be saved; why is told above.\n"), "{out}");
        for bad in ["bad1.jpg", "bad2.png", "bad3.jpg"] {
            assert_eq!(err.matches(&format!("{bad}\n  ")).count(), 1, "{bad} in {err}");
        }
        assert!(err.contains("bad1.jpg\n  Can't open bad1.jpg:\n  This file is empty"), "{err}");
        // Each file as a single `convert` writes it, and nothing else.
        let made = below(&dir.join(to));
        assert_eq!(made.len(), 37, "{made:?}");
        for n in 0..37 {
            let from = format!("in/IMG_{n}.{}", ["jpg", "ppm", "png", "tif"][n % 4]);
            let one = format!("one.{ext}");
            let options: &[&str] = if to == "jpeg" { &["--quality", "80"] } else { &[] };
            assert_eq!(run(&dir, &[&[from.as_str(), &one][..], options].concat()).0, 0);
            let same = std::fs::read(dir.join(&one)).unwrap() == std::fs::read(dir.join(to).join(format!("IMG_{n}.{ext}"))).unwrap();
            assert!(same, "{from} to {to}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A small part of a big picture is read from its file as the new one is written,
/// unless that is the file it takes the place of: alone, one of many, and also
/// when the picture is too big for the memory.
#[test]
fn a_part_of_a_big_picture_over_its_own_file() {
    let dir = scratch("over");
    picture(&dir.join("p.ppm"), 5200, 4400, 1);
    std::fs::create_dir(dir.join("in")).unwrap();
    for to in ["in/a.tif", "in/b.bmp", "in/c.png"] {
        assert_eq!(run(&dir, &["p.ppm", to]).0, 0, "{to}");
    }
    let part = ["--crop", "2000,900,1000,800"];
    for (file, format) in [("in/a.tif", "tiff"), ("in/b.bmp", "bmp")] {
        let kept = std::fs::read(dir.join(file)).unwrap();
        for more in [&[][..], &["--test-ram", "90000000"]] {
            let made = |to: &str| {
                let args = [&[file, to, "--format", format], &part[..], more].concat();
                let (code, out, err) = run(&dir, &args);
                assert_eq!((code, err.as_str()), (0, ""), "{args:?}");
                assert!(out.contains("1,000 \u{d7} 800 px"), "{out}");
                std::fs::read(dir.join(to)).unwrap()
            };
            let beside = made("beside");
            assert!(made(file) == beside, "{file} {more:?}: another file");
            std::fs::write(dir.join(file), &kept).unwrap();
        }
    }
    let many = |out: &str| {
        let args = [&["in", "--to", "tiff", "--out", out, "--if-exists", "replace"][..], &part].concat();
        let (code, said, err) = run(&dir, &args);
        assert_eq!((code, err.as_str()), (0, ""), "{args:?}: {said}");
        ["a.tif", "b.tif", "c.tif"].map(|name| std::fs::read(dir.join(out).join(name)).unwrap())
    };
    let beside = many("out");
    assert!(many("in") == beside);
    assert_eq!(below(&dir.join("in")), ["a.tif", "b.bmp", "b.tif", "c.png", "c.tif"]);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_line_of_json_for_each() {
    let dir = scratch("json");
    forty(&dir);
    picture(&dir.join("out/IMG_7.png"), 2, 2, 0);
    let (code, out, err) = run(&dir, &["in", "nowhere.jpg", "--to", "png", "--out", "out", "--json", "--if-exists", "skip", "--trace"]);
    assert_eq!((code, err.as_str()), (1, ""));
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 41 + 2, "{out}");
    let count = |what: &str| lines[..41].iter().filter(|l| l.contains(what)).count();
    assert_eq!((count("\"result\":\"saved\""), count("\"result\":\"failed\""), count("\"result\":\"skipped\"")), (36, 4, 1), "{out}");
    let seven = lines.iter().find(|l| l.contains("IMG_7.tif")).unwrap();
    assert!(seven.contains("\"result\":\"skipped\"") && seven.contains("\"error\":null"), "{seven}");
    let one = lines.iter().find(|l| l.contains("bad1.jpg")).unwrap();
    assert!(one.contains("\"width\":null") && one.contains("\"error\":\"Can't open bad1.jpg:\\nThis file is empty"), "{one}");
    let sum = "{\"result\":\"done\",\"saved\":36,\"failed\":4,\"skipped\":1,\"left_out\":0,\"not_begun\":0,\"bytes\":";
    assert!(lines[41].starts_with(sum) && lines[41].ends_with(",\"exit\":1}"), "{}", lines[41]);
    assert!(lines[42].starts_with("{\"cmd\":\"convert\",\"exit\":1,"), "{}", lines[42]);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn names_folders_and_what_is_there_already() {
    let dir = scratch("names");
    for (i, f) in ["in/a.ppm", "in/a.pnm", "in/b.ppm", "in/2/a.ppm", "in/2/10/c.ppm"].into_iter().enumerate() {
        picture(&dir.join(f), 4 + i, 3, i);
    }
    let go = |args: &[&str]| {
        let (code, out, err) = run(&dir, &[&["in", "--to", "png"], args].concat());
        assert_eq!((code, err.as_str()), (0, ""), "{out}");
        out
    };
    go(&["--out", "o"]);
    assert_eq!(below(&dir.join("o")), ["a-2.png", "a.png", "b.png"]);
    go(&["--out", "o", "--recurse"]);
    assert_eq!(below(&dir.join("o")), ["2/10/c.png", "2/a.png", "a-2.png", "a-3.png", "a-4.png", "a.png", "b-2.png", "b.png"]);
    let out = go(&["--out", "o", "--if-exists", "skip"]);
    assert_eq!(out, "No picture was saved.\n3 pictures skipped: a file of the new name is there already.\n");
    let first = std::fs::read(dir.join("o/a.png")).unwrap();
    std::fs::write(dir.join("o/a.png"), b"old").unwrap();
    go(&["--out", "o", "--if-exists", "replace"]);
    assert_eq!((below(&dir.join("o")).len(), std::fs::read(dir.join("o/a.png")).unwrap()), (8, first));

    // Into the pictures' own folder: never over one of them, but itself with `replace`.
    let pngs = dir.join("o");
    let before = std::fs::read(pngs.join("a.png")).unwrap();
    let mut args = vec!["o", "--to", "png", "--out", "o"];
    assert_eq!(run(&dir, &args).0, 0);
    assert_eq!(below(&pngs).iter().filter(|n| !n.contains('/')).count(), 12);
    assert_eq!(std::fs::read(pngs.join("a.png")).unwrap(), before);
    args.extend(["--if-exists", "replace"]);
    assert_eq!(run(&dir, &args).0, 0);
    assert_eq!(below(&pngs).len(), 14);
    assert_eq!(std::fs::read(pngs.join("a.png")).unwrap(), before, "made from itself, and lossless");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn what_cant_be_begun() {
    let dir = scratch("refused");
    picture(&dir.join("a.ppm"), 4, 3, 0);
    let refused = |args: &[&str]| {
        let (code, out, err) = run(&dir, &[&["a.ppm"], args].concat());
        assert_eq!(out, "", "{args:?}");
        (code, err)
    };
    let later = "Not yet: this tool can't save several pictures as the pages of one file yet.\n";
    assert_eq!(refused(&["--to", "pdf", "--out", "album.pdf"]), (3, later.into()));
    assert_eq!(refused(&["--to", "tiff", "--out", "album.tif"]), (3, later.into()));
    let (code, err) = refused(&["--to", "png", "--out", "b.png"]);
    assert_eq!((code, err.contains("--out must be a folder to save the pictures in, and 'b.png' is a file's name")), (2, true), "{err}");
    assert_eq!(refused(&["--to", "png", "--out", "a.ppm"]).0, 2, "a file that is there");
    let (code, err) = refused(&["--to", "png", "--out", "o", "--quality", "90"]);
    assert_eq!((code, err.contains("PNG (lossless) has no quality to choose") || err.contains("PNG has no quality to choose")), (2, true), "{err}");
    assert_eq!(refused(&["--to", "jxr", "--out", "o"]).0, 3, "no writer yet");
    assert_eq!(below(&dir), ["a.ppm"]);
    // A folder may be called so if it is there.
    std::fs::create_dir(dir.join("old.png")).unwrap();
    assert_eq!(run(&dir, &["a.ppm", "--to", "png", "--out", "old.png"]).0, 0);
    assert_eq!(below(&dir), ["a.ppm", "old.png/a.png"]);
    // No picture to be found is no failure; a name that isn't there is.
    std::fs::create_dir(dir.join("empty")).unwrap();
    assert_eq!(run(&dir, &["empty", "--to", "png", "--out", "o"]), (0, "No picture was saved.\n".into(), String::new()));
    assert_eq!(run(&dir, &["*.jpg", "--to", "png", "--out", "o"]).0, 1);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Whatever the memory and the cores: every file comes out, and it ends.
#[test]
fn any_memory_and_any_number_of_cores() {
    let dir = scratch("any");
    for n in 0..24 {
        picture(&dir.join(format!("in/{n}.ppm")), 50 + n * 37 % 400, 40 + n * 91 % 300, n);
    }
    picture(&dir.join("in/big.ppm"), 3000, 2000, 0);
    let mut first: Option<Vec<Vec<u8>>> = None;
    for (cores, ram) in [("1", "1"), ("2", "100000000"), ("5", "1000000"), ("32", "120000000"), ("32", "4000000000"), ("7", "200000000")] {
        let out = format!("o{cores}-{ram}");
        let began = Instant::now();
        let mut child = convert(&dir, &["in", "--to", "png", "--out", &out, "--test-workers", cores, "--test-ram", ram])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        while child.try_wait().unwrap().is_none() {
            if began.elapsed() > Duration::from_secs(60) {
                child.kill().unwrap();
                panic!("stuck with {cores} cores and {ram} bytes");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let made: Vec<Vec<u8>> = below(&dir.join(&out)).iter().map(|f| std::fs::read(dir.join(&out).join(f)).unwrap()).collect();
        if ram.len() > 8 {
            assert_eq!(made.len(), 25, "{cores} {ram}");
            assert!(*first.get_or_insert_with(|| made.clone()) == made, "{cores} {ram}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Ctrl+C (on Windows Ctrl+Break, which can be sent to one program) in the
/// middle of it: soon over, exit code 4, no `.part`, and what was saved is whole.
#[test]
fn ctrl_c_leaves_no_part() {
    let dir = scratch("stop");
    for n in 0..8 {
        picture(&dir.join(format!("in/{n}.ppm")), 5000, 4000, n);
    }
    let mut child = convert(&dir, &["in", "--to", "png", "--out", "o", "--test-workers", "3"]);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut child, 0x200); // CREATE_NEW_PROCESS_GROUP
    let mut child = child.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    // Once it writes.
    let began = Instant::now();
    while !below(&dir.join("o")).iter().any(|f| f.ends_with(".part")) {
        assert!(began.elapsed() < Duration::from_secs(60) && child.try_wait().unwrap().is_none(), "no .part seen");
    }
    if !stop(child.id()) {
        eprintln!("not tested: no console to press Ctrl+Break on");
        let _ = child.kill();
        return;
    }
    let pressed = Instant::now();
    let (code, out, err) = said(child.wait_with_output().unwrap());
    assert_eq!(code, 4, "{out}{err}");
    assert!(pressed.elapsed() < Duration::from_secs(5), "{:?}", pressed.elapsed());
    assert!(err.contains("Cancelled: ") && err.contains("not saved."), "{err}");
    let made = below(&dir.join("o"));
    assert!(made.len() < 8 && !made.iter().any(|f| f.ends_with(".part")), "{made:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Ctrl+C while the folders are still looked through.
#[test]
fn ctrl_c_while_it_looks() {
    let dir = scratch("looks");
    picture(&dir.join("in/a.ppm"), 4, 3, 0);
    // (Minutes of folders.)
    std::fs::write(dir.join("list.txt"), "in\n".repeat(3_000_000)).unwrap();
    let mut child = convert(&dir, &["@list.txt", "--to", "png", "--out", "o", "--json"]);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut child, 0x200); // CREATE_NEW_PROCESS_GROUP
    let mut child = child.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(700));
    assert!(child.try_wait().unwrap().is_none(), "it is through already");
    if !stop(child.id()) {
        let _ = child.kill();
        return;
    }
    let pressed = Instant::now();
    let (code, out, err) = said(child.wait_with_output().unwrap());
    assert_eq!((code, err.as_str()), (4, ""), "{out}");
    assert!(pressed.elapsed() < Duration::from_secs(3), "{:?}", pressed.elapsed());
    assert!(out.starts_with("{\"result\":\"cancelled\",\"saved\":0,") && out.contains(",\"not_begun\":1,"), "{out}");
    assert!(!dir.join("o").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A pipe is no picture, in a folder or by name. One with the list is waited
/// for, maybe for ever: a second Ctrl+C ends that.
#[test]
#[cfg(unix)]
fn a_pipe_and_a_second_ctrl_c() {
    use std::os::unix::process::ExitStatusExt;
    let dir = scratch("pipe");
    picture(&dir.join("in/a.ppm"), 4, 3, 0);
    assert!(Command::new("mkfifo").arg(dir.join("in/b.ppm")).status().unwrap().success());
    std::os::unix::fs::symlink(dir.join("in/b.ppm"), dir.join("in/c.ppm")).unwrap();
    assert_eq!(run(&dir, &["in", "--to", "png", "--out", "o"]).0, 0);
    assert_eq!(below(&dir.join("o")), ["a.png"]);
    let (code, _, err) = run(&dir, &["in/b.ppm", "--to", "png", "--out", "o"]);
    assert_eq!(code, 1);
    assert!(err.contains("Can't open b.ppm"), "{err}");
    let mut child = convert(&dir, &["@in/b.ppm", "--to", "png", "--out", "o"]).spawn().unwrap();
    for _ in 0..2 {
        std::thread::sleep(Duration::from_millis(700));
        assert!(child.try_wait().unwrap().is_none());
        assert!(stop(child.id()));
    }
    assert_eq!(child.wait().unwrap().signal(), Some(2));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Kinds that are decoded to be opened, small as files: told little memory,
/// they take their turns.
#[test]
fn little_memory_for_files_that_unpack_big() {
    let dir = scratch("memory");
    const W: usize = 3200;
    const H: usize = 3000;
    let bmp = |bits: usize| {
        let (colours, row) = (1 << bits, (W * bits).div_ceil(32) * 4);
        let head = 54 + colours * 4;
        let mut data = b"BM".to_vec();
        for n in [head + row * H, 0, head, 40, W, H, 1 | bits << 16, 0, row * H, 2835, 2835, colours, 0] {
            data.extend((n as u32).to_le_bytes());
        }
        data.extend((0..colours).flat_map(|c| [(c * 9) as u8, 200, (c * 5) as u8, 0]));
        data.resize(head + row * H, 0x5A);
        data
    };
    let mut tga = [0, 0, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0].to_vec();
    tga.extend([(W as u16).to_le_bytes(), (H as u16).to_le_bytes(), [24, 0x20]].concat());
    tga.extend([0xFF, 30, 200, 10].repeat(W * H / 128));
    let mut qoi = b"qoif".to_vec();
    qoi.extend([(W as u32).to_be_bytes(), (H as u32).to_be_bytes()].concat());
    qoi.extend([3, 0, 0xFE, 10, 200, 30]);
    let (runs, rest) = ((W * H - 1) / 62, (W * H - 1) % 62);
    qoi.extend([0xFD].repeat(runs));
    qoi.push(0xC0 | (rest - 1) as u8);
    qoi.extend([0, 0, 0, 0, 0, 0, 0, 1]);
    for (name, data) in [("one.bmp", bmp(1)), ("grey.bmp", bmp(8)), ("rle.tga", tga), ("run.qoi", qoi)] {
        let (stem, ext) = name.split_once('.').unwrap();
        std::fs::create_dir_all(dir.join(stem)).unwrap();
        std::fs::write(dir.join(name), &data).unwrap();
        for n in 0..16 {
            std::fs::hard_link(dir.join(name), dir.join(stem).join(format!("{n}.{ext}"))).unwrap();
        }
        // (Each takes 60 MB. All at once: 900.)
        let args = [stem, "--to", "jpeg", "--out", "o", "--if-exists", "replace", "--test-workers", "16", "--test-ram", "250000000", "--trace"];
        let (code, out, err) = run(&dir, &args);
        assert_eq!((code, err.as_str()), (0, ""), "{name}: {out}");
        let trace = out.lines().last().unwrap();
        let of = |key: &str| trace.split_once(&format!("\"{key}\":")).and_then(|(_, v)| v.split([',', '}']).next().unwrap().parse::<f64>().ok());
        let peak = of("peak_private_mb").or_else(|| of("peak_ws_mb")).expect("a peak");
        assert!(peak * 1048576.0 < 250e6, "{name}: {peak} MB");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Two at once into one folder: each picture that is told as saved is there.
#[test]
fn two_batches_into_one_folder() {
    let dir = scratch("two");
    for (n, d) in ["a", "b"].into_iter().enumerate() {
        for i in 0..40 {
            picture(&dir.join(format!("{d}/IMG_{i}.ppm")), 200 + n, 150, i);
        }
    }
    for (how, made) in [("rename", 80), ("skip", 40), ("replace", 40)] {
        let go = |d: &str| {
            let mut c = convert(&dir, &[d, "--to", "png", "--out", how, "--json", "--if-exists", how]);
            c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
        };
        let (a, b) = (go("a"), go("b"));
        let mut told = Vec::new();
        for (code, out, err) in [a, b].map(|c| said(c.wait_with_output().unwrap())) {
            assert_eq!((code, err.as_str()), (0, ""), "{out}");
            let saved = out.lines().filter(|l| l.contains("\"result\":\"saved\""));
            told.extend(saved.map(|l| l.split("\"out\":\"").nth(1).unwrap().split('"').next().unwrap().to_string()));
        }
        told.sort();
        let files = below(&dir.join(how));
        assert_eq!(files.len(), made, "{how}: {files:?}");
        if how != "replace" {
            assert_eq!(told.len(), made, "{how}: {told:?}");
            told.dedup();
            assert_eq!(told.len(), made, "{how}: two under one name");
        }
        for f in &files {
            let data = std::fs::read(dir.join(how).join(f)).unwrap();
            assert!(data.starts_with(b"\x89PNG") && data.ends_with(b"IEND\xAE\x42\x60\x82"), "{how}: {f}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Another program's file, put there while the picture is being made: it stays.
#[test]
fn a_file_that_comes_meanwhile() {
    let dir = scratch("meanwhile");
    picture(&dir.join("big.ppm"), 5000, 4000, 0);
    for n in 0.. {
        let out = dir.join(format!("o{n}"));
        let mut child = convert(&dir, &["big.ppm", "--to", "png", "--out", out.to_str().unwrap(), "--test-workers", "2"]).stdout(Stdio::null()).spawn().unwrap();
        while !below(&out).iter().any(|f| f.ends_with(".part")) && child.try_wait().unwrap().is_none() {}
        let mine = std::fs::File::create_new(out.join("big.png")).and_then(|mut f| std::io::Write::write_all(&mut f, b"mine"));
        assert_eq!(child.wait().unwrap().code(), Some(0));
        if mine.is_ok() {
            assert_eq!(below(&out), ["big-2.png", "big.png"]);
            assert_eq!(std::fs::read(out.join("big.png")).unwrap(), b"mine");
            break;
        }
        assert!(n < 9, "never while it was being made");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Names that only the file system knows to be one or two.
#[test]
fn names_as_files_not_as_text() {
    let dir = scratch("files");
    let png = |path: &str, seed| {
        picture(&dir.join("p.ppm"), 30, 20, seed);
        std::fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
        assert_eq!(run(&dir, &["p.ppm", path, "--format", "png"]).0, 0);
        std::fs::read(dir.join(path)).unwrap()
    };
    // The last sigma of a word: one name to Windows, two to `to_lowercase`.
    let green = png("in/\u{3bf}\u{3b4}\u{3bf}\u{3c3} 1.png", 1);
    let red = png("in/\u{39f}\u{394}\u{39f}\u{3a3} 1.jpg", 2);
    assert_eq!(run(&dir, &["in", "--to", "png", "--out", "in", "--if-exists", "replace"]).0, 0);
    let all: Vec<Vec<u8>> = below(&dir.join("in")).iter().map(|f| std::fs::read(dir.join("in").join(f)).unwrap()).collect();
    assert_eq!(all.len(), 3);
    assert!(all.contains(&green) && all.contains(&red));

    // A source that has the name Python writes under, and a stranger's file of that kind.
    let part = png("a.png.part", 3);
    picture(&dir.join("a.ppm"), 9, 9, 4);
    std::fs::create_dir_all(dir.join("o")).unwrap();
    std::fs::write(dir.join("o/a.png.part"), b"a download").unwrap();
    for out in [".", "o"] {
        assert_eq!(run(&dir, &["a.ppm", "a.png.part", "--to", "png", "--out", out]).0, 0);
    }
    assert_eq!(std::fs::read(dir.join("a.png.part")).unwrap(), part);
    assert_eq!(std::fs::read(dir.join("o/a.png.part")).unwrap(), b"a download");
    assert_eq!(below(&dir.join("o")), ["a.png", "a.png.part", "a.png.png"]);

    // As long as a name can be.
    let long = "x".repeat(251);
    picture(&dir.join("p.ppm"), 9, 9, 4);
    std::fs::create_dir_all(dir.join("long")).unwrap();
    #[cfg(windows)]
    let to = PathBuf::from(format!(r"\\?\{}\long\{long}.ppm", dir.display()));
    #[cfg(not(windows))]
    let to = dir.join(format!("long/{long}.ppm"));
    std::fs::rename(dir.join("p.ppm"), to).unwrap();
    let (code, out, err) = run(&dir, &["long", "--to", "png", "--out", "l"]);
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    assert_eq!(below(&dir.join("l")), [format!("{long}.png")]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(windows)]
fn stop(process: u32) -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn GenerateConsoleCtrlEvent(event: u32, group: u32) -> i32;
    }
    // SAFETY: a plain Win32 call: Ctrl+Break for the child's group.
    unsafe { GenerateConsoleCtrlEvent(1, process) != 0 }
}

#[cfg(unix)]
fn stop(process: u32) -> bool {
    extern "C" {
        fn kill(process: i32, signal: i32) -> i32;
    }
    // SAFETY: the C library's own call: SIGINT for the child.
    unsafe { kill(process as i32, 2) == 0 }
}
