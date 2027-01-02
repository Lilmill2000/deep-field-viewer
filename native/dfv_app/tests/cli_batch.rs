//! `dfv_app convert` of many files (PHASE6_DESIGN 6.5), run as the exe.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

#[path = "../../dfv_engine/tests/common/tries.rs"]
mod tries;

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
    assert_eq!((count("\"lost\":[],\"error\""), count("\"lost\":null,")), (36, 5), "{out}");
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
    let (code, err) = refused(&["--to", "png", "--out", "b.png"]);
    assert_eq!((code, err.contains("--out must be a folder to save the pictures in, and 'b.png' is a file's name")), (2, true), "{err}");
    assert_eq!(refused(&["--to", "png", "--out", "a.ppm"]).0, 2, "a file that is there");
    let (code, err) = refused(&["--to", "png", "--out", "o", "--quality", "90"]);
    assert_eq!((code, err.contains("PNG (lossless) has no quality to choose") || err.contains("PNG has no quality to choose")), (2, true), "{err}");
    assert_eq!(below(&dir), ["a.ppm"]);
    // A folder that can't be made: why is told, and the rest goes on.
    picture(&dir.join("in/a.ppm"), 4, 3, 0);
    picture(&dir.join("in/2/b.ppm"), 4, 3, 0);
    picture(&dir.join("o2/2"), 4, 3, 0);
    let (code, out, err) = run(&dir, &["in", "--recurse", "--to", "png", "--out", "o2"]);
    assert!(code == 1 && out.starts_with("Saved 1 picture in "), "{out}{err}");
    assert!(err.contains("Couldn't save b.png:") && err.contains("(a file of that name is there)"), "{err}");
    std::fs::remove_dir_all(dir.join("in")).unwrap();
    std::fs::remove_dir_all(dir.join("o2")).unwrap();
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

/// JPEG XR is read, and written, another way where many share the PC (PHASE6_DESIGN
/// 5.3): what is read is the same as alone, and what is written the same each time;
/// without loss it is also the file a single `convert` writes.
#[test]
fn many_jpeg_xrs_are_the_same_each_time() {
    let dir = scratch("jxr");
    for n in 0..6 {
        picture(&dir.join(format!("in/{n}.ppm")), 1100 + n * 37, 700 - n * 41, n);
        let (from, lossy, dense) = (format!("in/{n}.ppm"), format!("jxr/{n}.jxr"), format!("jxr/{n}-l.jxr"));
        std::fs::create_dir_all(dir.join("jxr")).unwrap();
        assert_eq!(run(&dir, &[&from, &lossy, "--quality", "85"]).0, 0);
        assert_eq!(run(&dir, &[&from, &dense, "--lossless"]).0, 0);
        assert_eq!(run(&dir, &[&lossy, &format!("one{n}.ppm")]).0, 0);
    }
    let made = |args: &[&str], out: &str, ext: &str, names: &str| -> Vec<Vec<u8>> {
        let (code, said, err) = run(&dir, &[args, &["--out", out, "--if-exists", "replace"]].concat());
        assert_eq!((code, err.as_str()), (0, ""), "{args:?}: {said}");
        (0..6).map(|n| std::fs::read(dir.join(out).join(format!("{n}{names}.{ext}"))).unwrap()).collect()
    };
    let read = |path: String| std::fs::read(dir.join(path)).unwrap();
    for cores in ["1", "9", "28"] {
        let ppm = made(&["jxr", "--to", "ppm", "--test-workers", cores], "read", "ppm", "");
        assert!((0..6).all(|n| ppm[n] == read(format!("one{n}.ppm"))), "{cores} cores");
        assert!((0..6).all(|n| read(format!("read/{n}-l.ppm")) == read(format!("in/{n}.ppm"))), "{cores} cores, without loss");
    }
    let first = made(&["in", "--to", "jxr", "--quality", "85"], "w1", "jxr", "");
    for cores in ["1", "28"] {
        assert!(made(&["in", "--to", "jxr", "--quality", "85", "--test-workers", cores], "w2", "jxr", "") == first, "{cores} cores");
        let dense = made(&["in", "--to", "jxr", "--lossless", "--test-workers", cores], "w3", "jxr", "");
        assert!((0..6).all(|n| dense[n] == read(format!("jxr/{n}-l.jxr"))), "{cores} cores, without loss");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Ctrl+C (on Windows Ctrl+Break, which can be sent to one program) in the
/// middle of it: soon over, exit code 4, no `.part`, and what was saved is whole.
#[test]
fn ctrl_c_leaves_no_part() {
    if elsewhere("ctrl_c_leaves_no_part") {
        return;
    }
    stopped("stop", &["in", "--to", "png", "--out", "o", "--test-workers", "3"], "not saved.");
    stopped("stop one", &["in/0.ppm", "o/0.png", "--test-workers", "2"], "Cancelled");
}

/// 8 pictures are in `in`; Ctrl+C comes when the first is being written to `o`.
/// (On a busy PC what was being written may be done before that: another try.)
fn stopped(name: &str, args: &[&str], says: &str) {
    let dir = scratch(name);
    for n in 0..8 {
        picture(&dir.join(format!("in/{n}.ppm")), 5000, 4000, n);
    }
    let o = dir.join("o");
    tries::tried(name, 3, || {
        let _ = std::fs::remove_dir_all(&o);
        std::fs::create_dir_all(&o).unwrap();
        let mut child = one_to_stop(&dir, args);
        // Once it writes.
        let began = Instant::now();
        while !below(&o).iter().any(|f| f.ends_with(".part")) {
            assert!(began.elapsed() < Duration::from_secs(60), "no .part seen");
            if child.try_wait().unwrap().is_some() {
                return Err(tries::raced("over before a .part was seen"));
            }
        }
        assert!(stop(child.id()));
        let pressed = Instant::now();
        let (code, out, err) = ended(child);
        let took = pressed.elapsed();
        if took >= Duration::from_secs(5) {
            return Err(format!("code {code} after {took:?}: {out}{err}").into());
        }
        if code == 0 {
            return Err(tries::raced(format!("over before it heard: {out}{err}")));
        }
        assert_eq!(code, 4, "{out}{err}");
        assert!(err.contains("Cancelled") && err.contains(says), "{err}");
        let made = below(&o);
        assert!(made.len() < 8 && !made.iter().any(|f| f.ends_with(".part")), "{made:?}");
        Ok(())
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `convert` in a group of its own, for `stop`.
fn one_to_stop(dir: &Path, args: &[&str]) -> std::process::Child {
    let mut child = convert(dir, args);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut child, 0x200 | tries::first()); // CREATE_NEW_PROCESS_GROUP
    child.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
}

/// How it ends, and what it said till then. One that hasn't heard is ended
/// after a minute: nobody waits for half an hour.
fn ended(mut child: std::process::Child) -> (i32, String, String) {
    fn read(mut from: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            let mut said = String::new();
            from.read_to_string(&mut said).unwrap();
            said
        })
    }
    let (out, err) = (read(child.stdout.take().unwrap()), read(child.stderr.take().unwrap()));
    let began = Instant::now();
    let code = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status.code().unwrap_or(-1);
        }
        if began.elapsed() > Duration::from_secs(60) {
            let _ = child.kill();
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    (code, out.join().unwrap(), err.join().unwrap())
}

/// Ctrl+C while the folders are still looked through.
#[test]
fn ctrl_c_while_it_looks() {
    if elsewhere("ctrl_c_while_it_looks") {
        return;
    }
    let dir = scratch("looks");
    picture(&dir.join("in/a.ppm"), 4, 3, 0);
    // (Minutes of folders.)
    std::fs::write(dir.join("list.txt"), "in\n".repeat(3_000_000)).unwrap();
    tries::tried("Ctrl+C while it looks", 1, || {
        let mut child = one_to_stop(&dir, &["@list.txt", "--to", "png", "--out", "o", "--json"]);
        listens(&mut child);
        std::thread::sleep(Duration::from_millis(300));
        assert!(child.try_wait().unwrap().is_none(), "it is through already");
        assert!(stop(child.id()));
        let pressed = Instant::now();
        let (code, out, err) = ended(child);
        let took = pressed.elapsed();
        if code as u32 == 0xC000_013A {
            return Err(tries::raced("ended by Windows: on the console, but not listening yet"));
        }
        assert_eq!((code, err.as_str()), (4, ""), "{out}");
        assert!(out.starts_with("{\"result\":\"cancelled\",\"saved\":0,") && out.contains(",\"not_begun\":1,"), "{out}");
        assert!(!dir.join("o").exists());
        if took < Duration::from_secs(3) { Ok(()) } else { Err(format!("{took:?}").into()) }
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Ctrl+C while a page far down a file is looked for, and while all of its pages are: a
/// million directories, each some way from the one before (P6-L10).
#[test]
fn ctrl_c_while_a_page_is_looked_for() {
    if elsewhere("ctrl_c_while_a_page_is_looked_for") {
        return;
    }
    let dir = scratch("far-page");
    const PAGES: u32 = 1_000_000;
    // (A directory: that it is 8 px wide and high, and nothing else.)
    let entries = [2u16.to_le_bytes().to_vec(), [256u16, 257].map(|tag| [&tag.to_le_bytes()[..], &[4, 0, 1, 0, 0, 0, 8, 0, 0, 0]].concat()).concat()].concat();
    let one = entries.len() as u32 + 4;
    let place = |n: u32| 8 + (n as u64 * 500_009 % PAGES as u64) as u32 * one;
    let mut file = vec![0; (8 + PAGES * one) as usize];
    file[..8].copy_from_slice(b"II*\0\x08\0\0\0");
    for n in 0..PAGES {
        let next = if n + 1 < PAGES { place(n + 1) } else { 0 };
        file[place(n) as usize..][..one as usize].copy_from_slice(&[&entries[..], &next.to_le_bytes()].concat());
    }
    std::fs::write(dir.join("a.tif"), &file).unwrap();
    let many = ["a.tif", "--to", "png", "--out", ".", "--page", "999999"];
    for args in [&["a.tif", "o.png", "--page", "999999"][..], &["a.tif", "o.pdf"], &many, &many[..5]] {
        // (macOS' ps doesn't tell who listens: there it is given a time to begin in, another one
        // when that was too long or too short. Seen on all three Macs of run 52077272613.)
        let mut begins = Duration::from_millis(400);
        // (Some 2 s without a stop on a fast PC, and hours over a slow line.)
        tries::tried("Ctrl+C while a page is looked for", 3, || {
            let mut child = one_to_stop(&dir, args);
            let began = Instant::now();
            while !cfg!(target_os = "macos") && hears(child.id()) == Some(false) {
                if child.try_wait().unwrap().is_some() {
                    return Err(tries::raced("over before it listened"));
                }
                assert!(began.elapsed() < Duration::from_secs(60), "it never listened");
            }
            std::thread::sleep(if cfg!(target_os = "macos") { begins } else { Duration::from_millis(100) });
            if cfg!(target_os = "macos") && child.try_wait().unwrap().is_some() {
                let was = begins;
                begins = was / 2;
                return Err(tries::raced(format!("{args:?}: over within {was:?}: {:?}", ended(child))));
            }
            assert!(stop(child.id()));
            let pressed = Instant::now();
            let (code, out, err) = ended(child);
            let took = pressed.elapsed();
            if code as u32 == 0xC000_013A {
                return Err(tries::raced("ended by Windows: on the console, but not listening yet"));
            }
            if cfg!(target_os = "macos") && code == -1 {
                let was = begins;
                begins = was * 3 / 2;
                return Err(tries::raced(format!("{args:?}: ended by the signal: not listening yet after {was:?}")));
            }
            if code != 4 || !err.contains("Cancelled") {
                return Err(format!("{args:?}: code {code} after {took:?}: {out}{err}").into());
            }
            if took < Duration::from_millis(500) { Ok(()) } else { Err(format!("{args:?}: {took:?}").into()) }
        });
    }
    assert_eq!(below(&dir), ["a.tif"]);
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
    // (A machine that stalls gives it the first signal so late that the second is no second one:
    // another try. This test stood still for 15 minutes once, as the time of day was set back.)
    tries::tried("a second Ctrl+C", 1, || {
        let mut child = convert(&dir, &["@in/b.ppm", "--to", "png", "--out", "o"]).spawn().unwrap();
        listens(&mut child);
        for _ in 0..2 {
            std::thread::sleep(Duration::from_millis(700));
            assert!(child.try_wait().unwrap().is_none());
            assert!(stop(child.id()));
        }
        let pressed = Instant::now();
        while child.try_wait().unwrap().is_none() {
            if pressed.elapsed() > Duration::from_secs(5) {
                child.kill().unwrap();
                child.wait().unwrap();
                return Err(tries::raced("still there after 5 s"));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(child.wait().unwrap().signal(), Some(2));
        Ok(())
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A TIFF of these pages, a strip each: NewSubfileType, width, height, whether it
/// is grey floats or 8-bit RGB, the compression, the strip.
fn tiff(pages: &[(u32, usize, usize, bool, u16, &[u8])]) -> Vec<u8> {
    let mut file = b"II*\0\0\0\0\0".to_vec();
    let mut link = 4;
    for &(subfile, w, h, float, compression, strip) in pages {
        let at = file.len();
        file.extend(strip);
        file.resize(file.len().next_multiple_of(2), 0);
        let depths = file.len();
        file.extend([8u16; 3].map(u16::to_le_bytes).concat());
        let here = file.len() as u32;
        file[link..link + 4].copy_from_slice(&here.to_le_bytes());
        let (w, h, spp) = (w as u32, h as u32, if float { 1 } else { 3 });
        let tags = [
            (254u16, 4u16, 1u32, subfile), (256, 4, 1, w), (257, 4, 1, h),
            (258, 3, spp, if float { 32 } else { depths as u32 }), (259, 3, 1, compression.into()),
            (262, 3, 1, if float { 1 } else { 2 }), (273, 4, 1, at as u32), (277, 3, 1, spp), (278, 4, 1, h),
            (279, 4, 1, strip.len() as u32), (339, 3, 1, if float { 3 } else { 1 }),
        ];
        file.extend((tags.len() as u16).to_le_bytes());
        for (tag, kind, count, value) in tags {
            file.extend([&tag.to_le_bytes()[..], &kind.to_le_bytes(), &count.to_le_bytes(), &value.to_le_bytes()].concat());
        }
        link = file.len();
        file.extend([0; 4]);
    }
    file
}

/// Many pictures into one file, all of its pages into files, and back.
#[test]
fn pages_of_one_file_and_files_of_one_page() {
    let dir = scratch("book");
    std::fs::create_dir_all(dir.join("in")).unwrap();
    let grey = |level: u8, w: usize, h: usize| vec![level; w * h * 3];
    let (a, b, c) = (grey(10, 5, 4), grey(90, 6, 3), grey(200, 7, 2));
    std::fs::write(dir.join("in/a.tif"), tiff(&[(0, 5, 4, false, 1, &a), (0, 6, 3, false, 1, &b)])).unwrap();
    std::fs::write(dir.join("in/b.ppm"), [&b"P6\n7 2\n255\n"[..], &c].concat()).unwrap();
    let pages = |name: &str| said(Command::new(APP).args(["info", name, "--json"]).current_dir(&dir).stdin(Stdio::null()).output().unwrap()).1;

    // All pages of all files, in their order; `--to` is what the name says.
    let (code, out, err) = run(&dir, &["in", "--out", "all.tif"]);
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    assert!(out.starts_with("Saved 2 pictures in all.tif  \u{b7}  3 pages  \u{b7}  "), "{out}");
    let sizes = r#""page_sizes":[{"from":1,"to":1,"width":5,"height":4},{"from":2,"to":2,"width":6,"height":3},{"from":3,"to":3,"width":7,"height":2}]"#;
    assert!(pages("all.tif").contains(sizes), "{}", pages("all.tif"));
    // The name is taken: another, none, or in its place.
    assert!(run(&dir, &["in", "--out", "all.tif"]).1.contains("all-2.tif"));
    let was = std::fs::read(dir.join("all.tif")).unwrap();
    let (code, out, _) = run(&dir, &["in/b.ppm", "--out", "all.tif", "--if-exists", "skip"]);
    assert!(code == 0 && std::fs::read(dir.join("all.tif")).unwrap() == was, "{out}");
    assert_eq!(run(&dir, &["in", "--out", "all-2.tif", "--if-exists", "replace"]).0, 0);
    assert!(std::fs::read(dir.join("all-2.tif")).unwrap() == was);
    let (code, out, _) = run(&dir, &["in", "--to", "pdf", "--out", "all.pdf", "--json"]);
    let line = out.lines().last().unwrap();
    assert!(code == 0 && line.starts_with(r#"{"result":"saved""#) && line.contains(r#""files":2,"pictures":3,"#), "{out}");

    // Whole or not at all.
    std::fs::write(dir.join("in/c.png"), "no picture").unwrap();
    let (code, out, err) = run(&dir, &["in", "--out", "bad.pdf"]);
    assert!(code == 1 && out.is_empty() && err.contains("c.png"), "{out}{err}");
    std::fs::remove_file(dir.join("in/c.png")).unwrap();
    std::fs::remove_file(dir.join("all.pdf")).unwrap();
    std::fs::remove_file(dir.join("all-2.tif")).unwrap();
    assert_eq!(below(&dir), ["all.tif", "in/a.tif", "in/b.ppm"]);

    // A file for each page, and all back into one.
    let (code, out, err) = run(&dir, &["all.tif", "in/b.ppm", "--to", "png", "--out", "o"]);
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    assert!(out.starts_with("Saved 2 pictures (4 files, one for each page) in o"), "{out}");
    assert_eq!(below(&dir.join("o")), ["all-001.png", "all-002.png", "all-003.png", "b.png"]);
    std::fs::remove_file(dir.join("o/b.png")).unwrap();
    assert_eq!(run(&dir, &["o", "--out", "back.tif"]).0, 0);
    assert!(pages("back.tif").contains(sizes), "{}", pages("back.tif"));
    // With `--page` one page, and its name is the file's.
    assert_eq!(run(&dir, &["all.tif", "--to", "ppm", "--out", "p", "--page", "2"]).0, 0);
    assert_eq!(below(&dir.join("p")), ["all.ppm"]);
    assert!(std::fs::read(dir.join("p/all.ppm")).unwrap() == [&b"P6\n6 3\n255\n"[..], &b].concat());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `--fit`, `--cover` and `--crop` are for each page, as they are for a file for each. (A
/// large JPEG is read smaller for that.)
#[test]
fn pages_are_made_smaller() {
    let dir = scratch("book-fit");
    picture(&dir.join("in/a.ppm"), 600, 400, 1);
    picture(&dir.join("big.ppm"), 2400, 1600, 2);
    picture(&dir.join("in/c.ppm"), 90, 200, 3);
    assert_eq!(run(&dir, &["big.ppm", "--to", "jpeg", "--out", "in"]).0, 0);
    std::fs::rename(dir.join("in/big.jpg"), dir.join("in/b.jpg")).unwrap();
    for (how, sizes) in [
        (&["--fit", "300x300"][..], [(300, 200), (300, 200), (90, 200)]),
        (&["--cover", "60x60"], [(60, 60); 3]),
        (&["--crop", "10,20,80,40", "--fit", "40"], [(40, 20); 3]),
    ] {
        let _ = std::fs::remove_dir_all(dir.join("o"));
        for args in [&["in", "--out", "all.tif", "--if-exists", "replace"][..], &["in", "--out", "all.pdf", "--if-exists", "replace"], &["in", "--to", "ppm", "--out", "o"], &["all.tif", "--to", "ppm", "--out", "o"]] {
            // (The last takes the pages out again, as they are.)
            let how = if args[0] == "in" { how } else { &[] };
            let (code, _, err) = run(&dir, &[args, how].concat());
            assert_eq!((code, err.as_str()), (0, ""), "{args:?} {how:?}");
        }
        for (i, name) in ["a", "b", "c"].into_iter().enumerate() {
            let page = std::fs::read(dir.join(format!("o/all-{:03}.ppm", i + 1))).unwrap();
            assert!(page.starts_with(format!("P6\n{} {}\n", sizes[i].0, sizes[i].1).as_bytes()), "{how:?} {name}");
            assert!(page == std::fs::read(dir.join(format!("o/{name}.ppm"))).unwrap(), "{how:?} {name}");
        }
        let pdf = std::fs::read(dir.join("all.pdf")).unwrap();
        let has = |what: String| pdf.windows(what.len()).filter(|w| *w == what.as_bytes()).count();
        for (w, h) in sizes {
            assert!(has(format!("/Width {w}")) > 0 && has(format!("/Height {h}")) > 0, "{how:?} {w} x {h}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A file of pages, or an animation, is never replaced by its first picture: a TIFF
/// keeps its pages, and of what keeps only one the file stays as it is.
#[test]
fn a_file_of_several_pictures_is_not_saved_over() {
    let dir = scratch("several");
    std::fs::create_dir_all(dir.join("in")).unwrap();
    let strip = vec![90u8; 5 * 4 * 3];
    let page = |subfile| (subfile, 5, 4, false, 1, &strip[..]);
    std::fs::write(dir.join("in/pages.tif"), tiff(&[page(0), page(0)])).unwrap();
    std::fs::write(dir.join("in/after small.tif"), tiff(&[page(0), page(1), page(2)])).unwrap();
    std::fs::write(dir.join("in/one.tif"), tiff(&[page(0)])).unwrap();
    std::fs::write(dir.join("in/small too.tif"), tiff(&[page(0), page(1)])).unwrap();
    // A PNG with an animation's chunk before its pixels.
    std::fs::write(dir.join("p.ppm"), [b"P6\n5 4\n255\n", &strip[..]].concat()).unwrap();
    assert_eq!(run(&dir, &["p.ppm", "p.png"]).0, 0);
    let png = std::fs::read(dir.join("p.png")).unwrap();
    let actl = b"\0\0\0\x08acTL\0\0\0\x02\0\0\0\0\xF3\x8D\x93\x70";
    std::fs::write(dir.join("in/moves.png"), [&png[..33], actl, &png[33..]].concat()).unwrap();
    let jxl = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures/jxl_lossless_anim.jxl");
    std::fs::copy(&jxl, dir.join("in/moves.jxl")).expect("dfv_engine/tests/fixtures/make.py makes it");
    std::fs::copy(jxl.with_file_name("avif_seq.avif"), dir.join("in/moves.avif")).unwrap();

    let all: Vec<(String, Vec<u8>)> = below(&dir.join("in")).into_iter().map(|f| (f.clone(), std::fs::read(dir.join("in").join(f)).unwrap())).collect();
    let pages = |name: &str| said(Command::new(APP).args(["info", name, "--json"]).current_dir(&dir).stdin(Stdio::null()).output().unwrap()).1;
    let (code, out, err) = run(&dir, &["in/*.tif", "--to", "tiff", "--out", "in", "--if-exists", "replace"]);
    assert!(code == 0 && err.is_empty() && out.starts_with("Saved 4 pictures"), "{out}{err}");
    for (name, was) in &all {
        let several = match name.as_str() {
            "pages.tif" | "after small.tif" => true,
            _ if name.ends_with(".tif") => false,
            _ => continue,
        };
        let path = format!("in/{name}");
        assert_eq!(pages(&path).contains("\"pages\":2"), several, "{name}");
        // One alone, over itself.
        std::fs::write(dir.join(&path), was).unwrap();
        let (code, _, err) = run(&dir, &[&path, &path]);
        assert_eq!((code, err.as_str(), pages(&path).contains("\"pages\":2")), (0, "", several), "{name}");
        // One of two pages may not stay alone.
        std::fs::write(dir.join(&path), was).unwrap();
        let (code, _, err) = run(&dir, &[&path, &path, "--page", "1"]);
        assert_eq!((code == 1, err.contains("The file has 2 pages, and only one would be kept.")), (several, several), "{name}: {err}");
        assert!(!several || std::fs::read(dir.join(&path)).unwrap() == *was, "{name}");
    }
    for (to, kept, saved, why) in [
        ("png", vec!["moves.png"], 0, "The file holds several pictures"),
        ("jxl", vec!["moves.jxl"], 0, "The file holds several pictures"),
        ("avif", vec!["moves.avif"], 0, "The file holds several pictures"),
    ] {
        let ext = to;
        let (code, out, err) = run(&dir, &[&format!("in/*.{ext}"), "--to", to, "--out", "in", "--if-exists", "replace"]);
        assert_eq!(code, 1, "{out}{err}");
        assert!(saved == 0 || out.starts_with(&format!("Saved {saved} pictures")), "{out}");
        for (name, was) in &all {
            if kept.contains(&name.as_str()) {
                assert!(err.contains(&format!("Couldn't save {name}:\n  {why}")), "{err}");
                assert!(std::fs::read(dir.join("in").join(name)).unwrap() == *was, "{name}");
                // One alone, and under another name.
                let path = format!("in/{name}");
                let (code, _, err) = run(&dir, &[&path, &path]);
                assert!(code == 1 && err.contains(why), "{err}");
                assert!(std::fs::read(dir.join(&path)).unwrap() == *was, "{name}");
                assert_eq!(run(&dir, &[&path, &format!("new.{ext}")]).0, 0);
            }
        }
    }
    assert_eq!(below(&dir.join("in")).len(), all.len());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A still picture and an animation in one file, of which one is left out: one line says
/// so, of one picture and of many; and the animation is never lost for good.
#[test]
fn what_is_beside_an_animation_is_told() {
    let dir = scratch("beside");
    std::fs::create_dir_all(dir.join("in")).unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures");
    for name in ["moving_default.png", "moving_still.avif", "moving_beside.avif", "moving_parts.png", "moving_lossy.avif", "avif_420.avif"] {
        std::fs::copy(fixtures.join(name), dir.join("in").join(name)).expect("dfv_engine/tests/fixtures/make.py makes it");
    }
    let (still, film) = ("The still picture that the file holds beside the animation is left out.", "The animation that the file holds beside the picture is left out.");
    for (name, to, told) in [
        ("moving_default.png", "gif", Some(still)),
        ("moving_default.png", "webp", Some(still)),
        ("moving_default.png", "png", Some(still)),
        ("moving_still.avif", "webp", Some(still)),
        ("moving_beside.avif", "jpg", Some(film)),
        ("moving_beside.avif", "webp", Some(film)),
        ("moving_beside.avif", "avif", Some(film)),
        ("moving_parts.png", "png", None),
        ("moving_lossy.avif", "webp", None),
        ("avif_420.avif", "png", None),
    ] {
        let (code, _, err) = run(&dir, &[&format!("in/{name}"), &format!("one.{to}")]);
        assert_eq!(code, 0, "{name} to {to}: {err}");
        assert_eq!(err.matches("left out").count(), told.map_or(0, |_| 1), "{name} to {to}: {err}");
        assert!(told.is_none_or(|told| err.contains(&format!("Note: {told}\n"))), "{name} to {to}: {err}");
    }
    let (code, _, err) = run(&dir, &["in/*", "--to", "webp", "--out", "out"]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("Note: 2 pictures with a still picture beside the animation: that picture is left out."), "{err}");
    assert!(err.contains("Note: 1 picture with an animation beside the picture: that animation is left out."), "{err}");
    let (_, out, _) = run(&dir, &["in/moving_default.png", "--to", "webp", "--out", "json", "--json"]);
    assert!(out.contains(still), "{out}");
    // Of a PNG the still picture is what is opened, of an AVIF the first frame.
    let told = |args: &[&str], want: &str| {
        let (code, _, err) = run(&dir, args);
        assert!(code == 0 && err.contains(want) && err.matches("This picture moves").count() == 1, "{args:?}: {err}");
    };
    let (still_is, frame_is) = ("This picture moves, and only the still picture beside its animation is saved.", "This picture moves, and only its first frame is saved.");
    told(&["in/moving_default.png", "one.jpg"], still_is);
    told(&["in/moving_default.png", "--to", "jpeg", "--out", "out"], still_is);
    told(&["in/moving_default.png", "in/avif_420.avif", "--out", "book.pdf"], still_is);
    told(&["in/moving_still.avif", "one.jpg"], frame_is);
    told(&["in/moving_parts.png", "one.jpg"], frame_is);
    // Over itself.
    let film = "The file holds an animation beside this picture, and it would be lost.";
    let still = "The file holds a still picture beside its animation, and it would be lost.";
    for (path, why, args) in [
        ("in/moving_beside.avif", film, &[][..]),
        ("in/moving_beside.avif", film, &["--to", "avif", "--out", "in", "--if-exists", "replace"]),
        ("in/moving_still.avif", still, &["--format", "webp"]),
        ("in/moving_still.avif", still, &["--format", "png"]),
        ("in/moving_still.avif", still, &["--format", "gif"]),
        ("in/moving_default.png", still, &["--format", "gif"]),
        ("in/moving_default.png", film, &["--page", "1"]),
        ("in/moving_default.png", still, &["--to", "png", "--out", "in", "--if-exists", "replace"]),
    ] {
        let was = std::fs::read(dir.join(path)).unwrap();
        let itself = if args.contains(&"--to") { &[path][..] } else { &[path, path] };
        let (code, _, err) = run(&dir, &[itself, args].concat());
        assert!(code == 1 && err.contains(why), "{path} {args:?}: {err}");
        assert!(err.contains("Couldn't save moving_") && !err.contains("Couldn't read"), "{path} {args:?}: {err}");
        assert!(std::fs::read(dir.join(path)).unwrap() == was, "{path} {args:?}");
    }
    assert_eq!(run(&dir, &["in/avif_420.avif", "in/avif_420.avif"]).0, 0);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A TIFF whose chain of pages is damaged: what is behind that is never thrown away,
/// and every save says that it lacks it.
#[test]
fn a_tiff_that_is_damaged_in_the_middle() {
    let dir = scratch("damaged");
    let strip = vec![90u8; 30 * 20 * 3];
    let sound = tiff(&[(0, 30, 20, false, 1, &strip[..]); 4]);
    // Where each directory lies, and the pointer that leads there.
    let (mut links, mut link) = (Vec::new(), 4);
    for _ in 0..4 {
        let at = u32::from_le_bytes(sound[link..link + 4].try_into().unwrap()) as usize;
        links.push((link, at));
        link = at + 2 + 11 * 12;
    }
    let with = |at: usize, bytes: &[u8]| [&sound[..at], bytes, &sound[at + bytes.len()..]].concat();
    for (name, file, pages) in [
        ("count.tif", with(links[2].1, &[0xFF, 0xFF]), 2),
        ("pointer.tif", with(links[2].0, &[0xFF, 0xFF, 0xFF, 0]), 2),
        ("cut.tif", sound[..links[2].1 + 50].to_vec(), 2),
        ("first.tif", with(links[1].1, &[0xFF, 0xFF]), 1),
    ] {
        std::fs::write(dir.join(name), &file).unwrap();
        for args in [&[name, name][..], &[name, name, "--page", "1"], &[name, "--to", "tiff", "--out", ".", "--if-exists", "replace"]] {
            let (code, out, err) = run(&dir, args);
            assert_eq!(code, 1, "{args:?}: {out}{err}");
            assert!(err.contains("would be lost") || err.contains("only one would be kept"), "{args:?}: {err}");
            assert!(std::fs::read(dir.join(name)).unwrap() == file, "{args:?}");
        }
        let says = if pages == 1 { "The file is damaged after its first page: only that is saved." } else { "The file is damaged after page 2: the pages up to there are saved." };
        for args in [&[name, "x.pdf"][..], &[name, "x.tif"], &[name, "--to", "png", "--out", "o"], &[name, "--to", "tiff", "--out", "o"], &[name, name, "--out", "all.pdf"]] {
            let (code, out, err) = run(&dir, args);
            assert!(code == 0 && err.contains(says), "{args:?}: {code} {out}{err}");
            let named = args.contains(&"--out");
            assert!(!named || err.contains(name), "{args:?}: {err}");
            let (_, out, _) = run(&dir, &[args, &["--json", "--if-exists", "replace"][..]].concat());
            assert!(!named || out.contains(says), "{args:?}: {out}");
        }
        let stem = name.strip_suffix(".tif").unwrap();
        let files = if pages == 1 { vec![format!("{stem}.png"), format!("{stem}.tif")] } else { vec![format!("{stem}-001.png"), format!("{stem}-002.png"), format!("{stem}.tif")] };
        assert_eq!(below(&dir.join("o")), files);
        std::fs::remove_dir_all(dir.join("o")).unwrap();
        // A page alone lacks nothing that was asked for.
        let (code, _, err) = run(&dir, &[name, "one.png", "--page", "1"]);
        assert_eq!((code, err.as_str()), (0, ""));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Page files are named after their file, whatever else has its plain name.
#[test]
fn names_of_page_files() {
    let dir = scratch("page names");
    let strip = vec![90u8; 5 * 4 * 3];
    let two = tiff(&[(0, 5, 4, false, 1, &strip[..]); 2]);
    std::fs::write(dir.join("a.tif"), &two).unwrap();
    let all = |more: &[&str]| run(&dir, &[more, &["--to", "png", "--out", "o"]].concat());
    // What an earlier version saved: the first page alone.
    for how in ["skip", "rename", "replace"] {
        let _ = std::fs::remove_dir_all(dir.join("o"));
        std::fs::create_dir_all(dir.join("o")).unwrap();
        std::fs::write(dir.join("o/a.png"), "old").unwrap();
        let (code, out, err) = all(&["a.tif", "--if-exists", how]);
        assert!(code == 0 && out.starts_with("Saved 1 picture (2 files, one for each page)"), "{how}: {out}{err}");
        assert_eq!(below(&dir.join("o")), ["a-001.png", "a-002.png", "a.png"], "{how}");
        assert_eq!(std::fs::read(dir.join("o/a.png")).unwrap(), b"old", "{how}");
    }
    // One of them gone: only that is made. And all there: nothing.
    std::fs::remove_file(dir.join("o/a-002.png")).unwrap();
    std::fs::write(dir.join("o/a-001.png"), "old").unwrap();
    assert_eq!(all(&["a.tif", "--if-exists", "skip"]).0, 0);
    assert_eq!((below(&dir.join("o")).len(), std::fs::read(dir.join("o/a-001.png")).unwrap()), (3, b"old".to_vec()));
    let (code, out, _) = all(&["a.tif", "--if-exists", "skip"]);
    assert!(code == 0 && out.contains("1 picture skipped"), "{out}");
    // A file of one page is skipped as ever.
    std::fs::write(dir.join("one.tif"), tiff(&[(0, 5, 4, false, 1, &strip)])).unwrap();
    std::fs::write(dir.join("o/one.png"), "old").unwrap();
    assert!(all(&["one.tif", "--if-exists", "skip"]).1.contains("1 picture skipped"));
    // Another picture of that name in the same run, and one of a page's name.
    std::fs::remove_dir_all(dir.join("o")).unwrap();
    std::fs::create_dir_all(dir.join("b")).unwrap();
    std::fs::write(dir.join("b/a.tif"), &two).unwrap();
    picture(&dir.join("a-001.ppm"), 9, 7, 1);
    for _ in 0..5 {
        let (code, out, err) = all(&["a.tif", "b/a.tif", "a-001.ppm", "--if-exists", "replace"]);
        assert_eq!(code, 0, "{out}{err}");
        assert_eq!(below(&dir.join("o")), ["a-001-2.png", "a-001.png", "a-002.png", "a-2-001.png", "a-2-002.png"]);
        let wide = std::fs::read(dir.join("o/a-001.png")).unwrap()[19];
        assert_eq!(wide, 9, "the picture that is alone has its name");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Of a file of which not all pages are saved it is told how many are.
#[test]
fn some_pages_are_told() {
    if elsewhere("some_pages_are_told") {
        return;
    }
    let dir = scratch("some pages");
    // One can't be read.
    let strip = vec![90u8; 5 * 4 * 3];
    let page = |compression| (0, 5, 4, false, compression, &strip[..]);
    std::fs::write(dir.join("a.tif"), tiff(&[page(1), page(9999), page(1)])).unwrap();
    let (code, out, err) = run(&dir, &["a.tif", "--to", "png", "--out", "o"]);
    assert!(code == 1 && out.starts_with("Saved 2 pages in o") && err.contains("Page 2 of 3: ") && err.contains("2 of 3 pages are saved."), "{out}{err}");
    let (_, out, _) = run(&dir, &["a.tif", "--to", "png", "--out", "o", "--if-exists", "replace", "--json"]);
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].contains(r#""result":"failed""#) && lines[0].contains(r#""files":2"#), "{out}");
    assert!(lines[1].contains(r#""saved":0,"failed":1,"#) && lines[1].contains(r#""files":2"#) && !lines[1].contains(r#""bytes":0"#), "{out}");
    // Stopped in the middle.
    let strip: Vec<u8> = (0..300 * 200 * 3u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
    std::fs::write(dir.join("k.tif"), tiff(&vec![(0, 300, 200, false, 1, &strip[..]); 1500])).unwrap();
    for json in [false, true] {
        tries::tried("a stop among pages", 3, || {
            let _ = std::fs::remove_dir_all(dir.join("o"));
            let args = ["k.tif", "--to", "png", "--out", "o", "--test-workers", "2", "--json"];
            let mut child = one_to_stop(&dir, &args[..if json { 8 } else { 7 }]);
            let began = Instant::now();
            while below(&dir.join("o")).iter().filter(|f| f.ends_with(".png")).count() < 5 {
                assert!(began.elapsed() < Duration::from_secs(60), "no page seen");
                if child.try_wait().unwrap().is_some() {
                    return Err(tries::raced("over before a page was seen"));
                }
            }
            assert!(stop(child.id()));
            let (code, out, err) = ended(child);
            if code == 0 {
                return Err(tries::raced(format!("over before it heard: {out}{err}")));
            }
            let made = below(&dir.join("o"));
            assert!(code == 4 && made.iter().all(|f| f.ends_with(".png")), "{code} {made:?}");
            let n = made.len();
            if json {
                assert!(out.lines().next().unwrap().contains(r#""result":"cancelled""#), "{out}");
                let last = out.lines().last().unwrap();
                let bytes: u64 = made.iter().map(|f| std::fs::metadata(dir.join("o").join(f)).unwrap().len()).sum();
                assert!(last.contains(r#""saved":0,"#) && last.contains(r#""not_begun":1,"#), "{out}");
                assert!(last.contains(&format!(r#""bytes":{bytes},"files":{n},"#)), "{n}, {bytes}: {out}");
            } else {
                let of = |n: usize| if n < 1000 { n.to_string() } else { format!("{},{:03}", n / 1000, n % 1000) };
                assert!(out.starts_with(&format!("Saved {} pages in o", of(n))), "{n}: {out}");
                assert!(err.contains(&format!("{} of 1,500 pages are saved.", of(n))) && err.contains("Cancelled: 1 picture not saved."), "{n}: {err}");
            }
            Ok(())
        });
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Nor is one that holds a mask, or a small second picture that is no page: a save
/// would throw it away.
#[test]
fn a_mask_is_not_saved_over_either() {
    let dir = scratch("mask");
    std::fs::create_dir_all(dir.join("in")).unwrap();
    let (large, small) = (vec![90u8; 40 * 32 * 3], vec![20u8; 10 * 8 * 3]);
    let page = |subfile| (subfile, 40, 32, false, 1, &large[..]);
    let tiny = |subfile| (subfile, 10, 8, false, 1, &small[..]);
    let files = [
        ("mask.tif", tiff(&[page(0), page(4)]), true),
        ("mask of a copy.tif", tiff(&[page(0), tiny(1), tiny(5), tiny(4)]), true),
        ("small second.tif", tiff(&[page(0), tiny(0)]), true),
        ("copies and a mask.tif", tiff(&[tiny(1), tiny(4)]), true),
        ("copies.tif", tiff(&[page(0), tiny(1), tiny(5)]), false),
        ("nothing but copies.tif", tiff(&[page(1), tiny(1)]), false),
    ];
    for (name, file, kept) in &files {
        let path = format!("in/{name}");
        std::fs::write(dir.join(&path), file).unwrap();
        let (code, _, err) = run(&dir, &[&path, "new.tif"]);
        assert_eq!((code, err.as_str()), (0, ""), "{name}");
        let (code, _, err) = run(&dir, &[&path, &path]);
        let same = std::fs::read(dir.join(&path)).unwrap() == *file;
        let told = err.contains("The file holds another picture beside this one (a mask, or a small second picture), and it would be lost.");
        assert_eq!((code == 1, told, same), (*kept, *kept, *kept), "{name}: {err}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `--page`, of one file and of many, and what `info` says of pages.
#[test]
fn a_page_of_a_tiff() {
    let dir = scratch("page");
    std::fs::create_dir_all(dir.join("in")).unwrap();
    let grey = |level: u8, w: usize, h: usize| vec![level; w * h * 3];
    let (a, b, c) = (grey(10, 5, 4), grey(90, 6, 3), grey(200, 6, 3));
    let pages = tiff(&[(0, 5, 4, false, 1, &a), (1, 5, 4, false, 1, &a), (0, 6, 3, false, 1, &b), (0, 6, 3, false, 1, &c)]);
    std::fs::write(dir.join("in/pages.tif"), &pages).unwrap();
    std::fs::write(dir.join("in/one.tif"), tiff(&[(0, 5, 4, false, 1, &a)])).unwrap();
    let ppm = |name: &str| std::fs::read(dir.join(name)).unwrap();
    let (first, second, third) = ([&b"P6\n5 4\n255\n"[..], &a].concat(), [&b"P6\n6 3\n255\n"[..], &b].concat(), [&b"P6\n6 3\n255\n"[..], &c].concat());

    // Without a wish the first is saved, and that there are more is said.
    let (code, _, err) = run(&dir, &["in/pages.tif", "p0.ppm"]);
    assert_eq!((code, err.as_str()), (0, "Note: The file has 3 pages, and the first is saved. --page saves another.\n"));
    assert!(ppm("p0.ppm") == first);
    for (n, want) in [("1", &first), ("2", &second), ("3", &third)] {
        let (code, _, err) = run(&dir, &["in/pages.tif", "p.ppm", "--page", n]);
        assert_eq!((code, err.as_str()), (0, ""), "page {n}");
        assert!(ppm("p.ppm") == *want, "page {n}");
    }
    let (code, _, err) = run(&dir, &["in/pages.tif", "p4.ppm", "--page", "4"]);
    assert!(code == 1 && err.contains("This file has no page 4: it ends with page 3."), "{code} {err}");
    // Over itself no page may stay alone.
    let (code, _, err) = run(&dir, &["in/pages.tif", "in/pages.tif", "--page", "2"]);
    assert!(code == 1 && err.contains("The file has 3 pages, and only one would be kept."), "{code} {err}");
    assert!(ppm("in/pages.tif") == pages);

    // Of many: the second of each that has one.
    let (code, out, err) = run(&dir, &["in", "--to", "ppm", "--out", "out", "--page", "2"]);
    assert!(code == 1 && out.starts_with("Saved 1 picture"), "{out}{err}");
    assert!(err.contains("Can't open one.tif:\n  This file has no page 2"), "{err}");
    assert_eq!(below(&dir.join("out")), ["pages.ppm"]);
    assert!(ppm("out/pages.ppm") == second);

    let info = |more: &[&str]| said(Command::new(APP).arg("info").args(more).current_dir(&dir).stdin(Stdio::null()).output().unwrap()).1;
    assert!(info(&["in/pages.tif"]).contains("\npages: 3: 1, 5 x 4 px; 2 to 3, each 6 x 3 px\n"), "{}", info(&["in/pages.tif"]));
    assert!(info(&["in/pages.tif", "--json"]).contains(
        r#""pages":3,"page_sizes":[{"from":1,"to":1,"width":5,"height":4},{"from":2,"to":3,"width":6,"height":3}]"#
    ), "{}", info(&["in/pages.tif", "--json"]));
    assert!(!info(&["in/one.tif"]).contains("pages") && info(&["in/one.tif", "--json"]).contains("\"pages\":1}"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// What a person should know of the folder and the names, at the end.
#[test]
fn numbers_and_unfinished_files_are_told() {
    let dir = scratch("told");
    picture(&dir.join("in/a.ppm"), 9, 9, 0);
    picture(&dir.join("in/b.ppm"), 9, 9, 1);
    assert_eq!(run(&dir, &["in/a.ppm", "in/a.png"]).0, 0);
    let left = "dfv-0123456789abcdef-12.part";
    for f in [left, "dfv-0123-1.part", "mine.part"] {
        std::fs::write(dir.join("in").join(f), b"half").unwrap();
    }
    let replace = ["in", "--to", "png", "--out", "in", "--if-exists", "replace"];
    let (code, out, err) = run(&dir, &replace);
    assert_eq!(code, 0);
    assert!(out.ends_with("\n1 picture saved with a number after the name: another one given has that name, and is never written over.\n"), "{out}");
    assert!(err.starts_with("1 unfinished file was in the folder before.") && err.matches(".part").count() == 1 && err.contains(left), "{err}");
    // (Again: a-2.png is a picture given now, too.)
    let (_, out, _) = run(&dir, &[&replace[..], &["--json"]].concat());
    let sum = out.lines().last().unwrap();
    assert!(sum.contains("\"saved\":5,") && sum.contains(",\"numbered\":2,\"unfinished\":1,"), "{sum}");
    let (_, out, err) = run(&dir, &["in/b.ppm", "--to", "png", "--out", "o"]);
    assert_eq!((out.lines().count(), err.as_str()), (1, ""), "{out}");
    assert_eq!(std::fs::read(dir.join("in").join(left)).unwrap(), b"half", "and left alone");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Kinds that are decoded to be opened, small as files, and those that take more
/// than their size tells: told little memory, they take their turns.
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
    // A sample of its numbers is looked at to open it: 2 million of 24 bytes.
    let floats: Vec<u8> = (0..1400 * 1400).flat_map(|n| (n as f32).to_le_bytes()).collect();
    let floats = tiff(&[(0, 1400, 1400, true, 1, &floats)]);
    // One strip, which each task of the load unpacks for itself (PackBits: runs of 128).
    let strip = tiff(&[(0, W, H, false, 32773, &[0x81, 77].repeat(W * H * 3 / 128))]);
    for (name, data) in
        [("one.bmp", bmp(1)), ("grey.bmp", bmp(8)), ("rle.tga", tga), ("run.qoi", qoi), ("float.tif", floats), ("strip.tif", strip)]
    {
        let (stem, ext) = name.split_once('.').unwrap();
        std::fs::create_dir_all(dir.join(stem)).unwrap();
        std::fs::write(dir.join(name), &data).unwrap();
        for n in 0..16 {
            std::fs::hard_link(dir.join(name), dir.join(stem).join(format!("{n}.{ext}"))).unwrap();
        }
        // (Each takes 60 MB. All at once: 900.)
        let args = [stem, "--to", "jpeg", "--out", "o", "--if-exists", "replace", "--test-workers", "16", "--test-ram", "250000000", "--trace"];
        let (code, out, err) = run(&dir, &args);
        assert!(code == 0 && (err.is_empty() || err.starts_with("Note: 16 pictures with more bits")), "{name}: {out}{err}");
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
    // Too long with a number, or with the new ending: the name is cut.
    for _ in 0..2 {
        assert_eq!(run(&dir, &["long", "--to", "png", "--out", "l"]).0, 0);
    }
    assert_eq!(run(&dir, &["long", "--to", "tiff", "--out", "l"]).0, 0);
    let cut = &long[..249];
    assert_eq!(below(&dir.join("l")), [format!("{cut}-2.png"), format!("{cut}-3.png"), format!("{long}.png"), format!("{long}.tif")]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Waits until the program is there to be told to stop: before that nothing of
/// Ctrl+C reaches it on Windows, and elsewhere it would just end. (A busy
/// machine takes a second and more to start one.)
fn listens(child: &mut std::process::Child) {
    let began = Instant::now();
    while hears(child.id()) == Some(false) {
        if cfg!(target_os = "macos") && began.elapsed() > Duration::from_secs(5) {
            return; // (Should macOS' ps not tell, five seconds are long enough.)
        }
        assert!(began.elapsed() < Duration::from_secs(60) && child.try_wait().unwrap().is_none(), "it never listened");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whether the test was done in a process of its own that has a console, for want
/// of one here to press Ctrl+Break on (started by a program without a window).
#[cfg(windows)]
fn elsewhere(test: &str) -> bool {
    const AGAIN: &str = "DFV_TEST_ON_A_CONSOLE";
    if hears(0).is_some() {
        return false;
    }
    assert!(std::env::var_os(AGAIN).is_none(), "no console, and none can be made");
    let mut again = Command::new(std::env::current_exe().unwrap());
    std::os::windows::process::CommandExt::creation_flags(&mut again, 0x0800_0000); // CREATE_NO_WINDOW: a console without one
    let done = said(again.args(["--exact", test, "--nocapture"]).env(AGAIN, "1").output().unwrap());
    assert!(done.0 == 0 && done.1.contains("1 passed"), "{done:?}");
    true
}

#[cfg(unix)]
fn elsewhere(_: &str) -> bool {
    false
}

/// Whether it is on our console; None: we have none.
#[cfg(windows)]
fn hears(process: u32) -> Option<bool> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetConsoleProcessList(list: *mut u32, room: u32) -> u32;
    }
    let mut list = [0u32; 4096];
    // SAFETY: a plain Win32 call that writes no more than there is room for.
    let n = unsafe { GetConsoleProcessList(list.as_mut_ptr(), list.len() as u32) };
    (n > 0).then(|| list.contains(&process))
}

/// Whether it takes care of SIGINT itself.
#[cfg(unix)]
fn hears(process: u32) -> Option<bool> {
    let told = if cfg!(target_os = "linux") {
        let status = std::fs::read_to_string(format!("/proc/{process}/status")).unwrap_or_default();
        status.lines().find_map(|l| l.strip_prefix("SigCgt:")).unwrap_or_default().to_string()
    } else {
        let out = Command::new("ps").args(["-o", "caught=", "-p", &process.to_string()]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    Some(u64::from_str_radix(told.trim(), 16).is_ok_and(|signals| signals & 1 << (2 - 1) != 0))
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

/// Several pictures in one file with a pool of one thread, as on a PC with one CPU: what a
/// frame needs is made on that very thread. (As PNG it waited for ever: P6-W5b's review.)
#[test]
fn several_pictures_on_one_thread() {
    let dir = scratch("one-thread");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures");
    for (from, to) in [("moving_parts.gif", "a.png"), ("moving_parts.gif", "a.webp"), ("moving_big.apng", "a.gif"), ("tif_two_pages.tif", "a.pdf"), ("tif_two_pages.tif", "a.tif")] {
        std::fs::copy(fixtures.join(from), dir.join(from)).unwrap();
        let mut child = convert(&dir, &[from, to]).env("DFV_POOL_THREADS", "1").stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let began = Instant::now();
        let ended = loop {
            match child.try_wait().unwrap() {
                None if began.elapsed() < Duration::from_secs(60) => std::thread::sleep(Duration::from_millis(5)),
                ended => break ended,
            }
        };
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(ended.and_then(|e| e.code()), Some(0), "{from:?} to {to}");
        std::fs::remove_file(dir.join(to)).unwrap();
    }
    std::fs::remove_dir_all(dir).unwrap();
}
