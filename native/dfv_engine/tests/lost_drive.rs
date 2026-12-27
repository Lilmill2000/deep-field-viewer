//! Files whose drive goes away while they are read, and files on drives that can go
//! away (P6-S6), on Windows: every fixture opened whole, with its end lost under the
//! mapping, and from a folder that counts as a stick. No stick is needed and no rights:
//! pages of the engine's own view are made unreadable (`drives::pretend`). The true
//! error of such a page is in `mapped`'s tests.
#![cfg(windows)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use common::fixture as fixtures;
use dfv_engine::{drives, messages, Budget, Error, ErrorKind};

const BUDGET: Budget = Budget { ram: 8 << 30, workers: 4 };

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("dfv_lost_{}_{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    /// `file` in a folder called `folder`.
    fn put(&self, folder: &str, file: &Path) -> PathBuf {
        let to = self.0.join(folder).join(file.file_name().unwrap());
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(file, &to).unwrap();
        to
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

type Seen = Result<(u32, u32, Vec<u8>, Option<String>), Error>;

fn load(path: &Path) -> Seen {
    fixtures::load(path, BUDGET).map(|(s, rgb, o)| (s.header().width, s.header().height, rgb, o.warning))
}

fn went(e: &Error) -> bool {
    e.kind == ErrorKind::Os && e.reason == messages::DRIVE_WENT
}

/// Every picture among the fixtures that is longer than two pages.
fn long_ones() -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = Vec::new();
    let mut folders = vec![fixtures::dir()];
    while let Some(f) = folders.pop() {
        for e in fs::read_dir(&f).unwrap_or_else(|e| panic!("{}: {e}; run make.py first", f.display())) {
            let p = e.unwrap().path();
            let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            if p.is_dir() {
                folders.push(p);
            } else if !["json", "rgb", "npy", "icc", "raw", "rgb16", "rgb8", "full", "rich", "in", "lzw"].contains(&&ext[..]) && fs::metadata(&p).unwrap().len() > 8192 {
                all.push(p);
            }
        }
    }
    all.sort();
    all
}

/// Whatever is lost, and whoever reads it (our readers, a C library, Windows' own): the
/// answer is the words about the drive, or the picture as it is when it was whole
/// without what is lost. Never a wrong picture, and never the program's end.
#[test]
fn every_kind_with_its_end_lost() {
    drives::pretend();
    let dir = Scratch::new("every");
    let files = long_ones();
    assert!(files.len() > 1000, "{}", files.len());
    let (next, wrong) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    // [told, whole all the same, refused when sound too], mapped and read.
    let counts = [const { [const { AtomicUsize::new(0) }; 3] }; 2];
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                loop {
                    // (Two of one name can be read at once: a folder for each.)
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(file) = files.get(i) else { break };
                    let (n, size) = (file.file_name().unwrap().to_string_lossy().into_owned(), fs::metadata(file).unwrap().len());
                    let sound = load(&dir.put(&format!("{i}"), file));
                    let half = (size / 2).next_multiple_of(4096).min((size - 1) / 4096 * 4096);
                    for (road, folder) in [(0, format!("{i}/lost{half}")), (0, format!("{i}/lost4096")), (1, format!("{i}/stick/lost{half}"))] {
                        let lost = load(&dir.put(&folder, file));
                        let what = match (&sound, &lost) {
                            (_, Err(e)) if went(e) => 0,
                            (Ok(a), Ok(b)) if a == b => 1,
                            (Err(a), Err(b)) if a.kind == b.kind => 2,
                            (a, b) => {
                                let brief = |s: &Seen| s.as_ref().map(|s| (s.0, s.1, s.3.clone())).map_err(|e| (e.kind, e.reason.clone(), e.said.clone()));
                                wrong.lock().unwrap().push(format!("{folder}/{n}: {:?}, sound {:?}", brief(b), brief(a)));
                                continue;
                            }
                        };
                        counts[road][what].fetch_add(1, Ordering::Relaxed);
                    }
                    // (Whatever read them has let go of them.)
                    fs::remove_dir_all(dir.0.join(i.to_string())).unwrap();
                }
            });
        }
    });
    let counts = counts.each_ref().map(|c| c.each_ref().map(|n| n.load(Ordering::Relaxed)));
    println!("{} files; [told, whole all the same, refused anyway]: mapped {:?}, read {:?}", files.len(), counts[0], counts[1]);
    let wrong = wrong.into_inner().unwrap();
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
    assert!(counts[0][0] > files.len() && counts[1][0] > files.len() / 2, "{counts:?}");
}

/// Whether a picture's colours are Adobe RGB, asked before an old preview of it is shown
/// (`adobe_rgb::is_of_file`): where the drive goes away as it is asked, the answer is yes,
/// and that preview isn't believed (P6-L10).
#[test]
fn the_colours_of_a_file_that_is_lost() {
    use dfv_engine::colour::adobe_rgb::is_of_file;
    drives::pretend();
    let dir = Scratch::new("colours");
    // A JPEG with 60,000 bytes of a comment before what would say it is Adobe RGB.
    let sound = fs::read(fixtures::dir().join("dfv_420.jpg")).unwrap();
    let mut long = sound[..2].to_vec();
    long.extend([0xFF, 0xFE, 0xEA, 0x62]);
    long.resize(long.len() + 60_000, b' ');
    long.extend(&sound[2..]);
    fs::write(dir.0.join("long.jpg"), &long).unwrap();
    let long = dir.0.join("long.jpg");
    assert!(!is_of_file(&dir.put("whole", &long)));
    for folder in ["lost8192", "stick/lost8192"] {
        assert!(is_of_file(&dir.put(folder, &long)), "{folder}");
    }
    // A TIFF is read, not mapped.
    let at_the_end = |p: &PathBuf| {
        let head: [u8; 8] = fs::read(p).unwrap()[..8].try_into().unwrap();
        head[..4] == *b"II*\0" && u32::from_le_bytes(head[4..].try_into().unwrap()) > 8192
    };
    let tiff = long_ones().into_iter().find(|p| p.extension().is_some_and(|e| e == "tif") && at_the_end(p)).unwrap();
    assert!(!is_of_file(&dir.put("whole", &tiff)));
    assert!(is_of_file(&dir.put("lost8192", &tiff)));
    // And of every kind that is asked, nothing worse than an answer.
    let mut asked = 0;
    for file in long_ones() {
        if file.extension().is_some_and(|e| ["jpg", "heic", "heif", "tif"].iter().any(|k| e == *k)) {
            is_of_file(&dir.put(&format!("{asked}/lost4096"), &file));
            asked += 1;
        }
    }
    assert!(asked > 100, "{asked}");
}

/// The same picture from a drive that can go away as from one built in.
#[test]
fn every_kind_from_a_stick() {
    drives::pretend();
    let dir = Scratch::new("stick");
    let files = long_ones();
    let (next, wrong) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(file) = files.get(i) else { break };
                    let (disk, stick) = (dir.put(&format!("{i}"), file), dir.put(&format!("{i}/stick"), file));
                    let same = match (load(&disk), load(&stick)) {
                        (Ok(a), Ok(b)) => a == b,
                        (Err(a), Err(b)) => a.kind == b.kind,
                        _ => false,
                    };
                    if !same {
                        wrong.lock().unwrap().push(file.display().to_string());
                    }
                    // (Whatever read it has let go of it.)
                    fs::remove_dir_all(dir.0.join(i.to_string())).unwrap();
                }
            });
        }
    });
    let wrong = wrong.into_inner().unwrap();
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
}

/// TIFFs too big for the memory, held reduced and read again in parts: from a stick as
/// from a disk; and with their end lost, words from both.
#[test]
fn a_tiff_too_big_for_memory() {
    use dfv_engine::{How, Store};
    drives::pretend();
    let dir = Scratch::new("big");
    let (w, h) = (3000u32, 2400u32);
    let of = |name: &str| fixtures::dir().join(name);
    let plain = dir.0.join("plain.tif");
    fs::write(&plain, plain_tiff(w, h)).unwrap();
    let mut files = vec![plain];
    // One of strips, compressed: the longest there is among the fixtures.
    let packed = long_ones().into_iter().filter(|p| p.extension().is_some_and(|e| e == "tif")).max_by_key(|p| fs::metadata(p).unwrap().len());
    files.push(packed.unwrap_or_else(|| of("none.tif")));
    let held = |path: &Path, ram: u64| -> Result<(u8, Vec<u8>, Option<Vec<u8>>), Error> {
        let store = Store::open_how(path, Budget { ram, workers: 4 }, How { held: true, ..How::default() })?;
        let frame = store.frame()?;
        store.load(&frame)?;
        let (sw, sh) = (store.header().width, store.header().height);
        // SAFETY: the load has ended; nothing writes it any more.
        let rows = unsafe { frame.rows_at(0, frame.height()) }.to_vec();
        // (Of one shown straight from its file, who shows it asks.)
        frame.kept()?;
        let part = if store.header().top == 0 { None } else {
            let never = std::sync::atomic::AtomicI32::new(0);
            Some(store.region_reader()?.read(sw / 3, sh / 2, sw / 3 + 200, sh / 2 + 300, &never, 2)?)
        };
        Ok((store.header().top as u8, rows, part))
    };
    for (i, file) in files.iter().enumerate() {
        // As much as makes it too big: half of its pixels.
        let whole = held(file, 8 << 30).unwrap();
        for ram in [8u64 << 30, whole.1.len() as u64] {
            let disk = held(&dir.put(&format!("{i}"), file), ram).unwrap();
            let stick = held(&dir.put(&format!("{i}/stick"), file), ram).unwrap();
            if i == 0 && ram < 1 << 30 {
                // (On a disk it takes no memory, whatever its size: it is shown from the file.)
                assert!(disk.0 == 0 && disk.1 == whole.1 && stick.0 > 0, "held reduced: {}, {}", disk.0, stick.0);
                let row = |y: u32| &whole.1[((y * w + w / 3) * 3) as usize..][..600];
                assert!(stick.2.unwrap() == (h / 2..h / 2 + 300).flat_map(|y| row(y).to_vec()).collect::<Vec<u8>>());
            } else {
                assert!(disk == stick, "{}, {ram}", file.display());
                assert!((disk.0 > 0) == (ram < 1 << 30), "held reduced: {}", disk.0);
            }
            let half = fs::metadata(file).unwrap().len() / 8192 * 4096;
            for road in ["", "stick/"] {
                let e = held(&dir.put(&format!("{i}/{road}lost{half}"), file), ram).err();
                assert!(e.as_ref().is_some_and(went), "{road}{}: {e:?}", file.display());
            }
        }
    }
}

/// A plain RGB TIFF in one run of rows: on a disk it is shown straight from the file.
fn plain_tiff(w: u32, h: u32) -> Vec<u8> {
    let mut t = b"II*\0\x08\0\0\0\x09\0".to_vec();
    for (id, kind, n, v) in [
        (256u16, 4u16, 1u32, w), (257, 4, 1, h), (258, 3, 3, 122), (259, 3, 1, 1), (262, 3, 1, 2),
        (273, 4, 1, 128), (277, 3, 1, 3), (278, 4, 1, h), (279, 4, 1, w * h * 3),
    ] {
        t.extend([id.to_le_bytes(), kind.to_le_bytes()].concat());
        t.extend([n.to_le_bytes(), v.to_le_bytes()].concat());
    }
    t.extend([0, 0, 0, 0, 8, 0, 8, 0, 8, 0]);
    t.extend((0..h).flat_map(|y| (0..w).flat_map(move |x| [(x * 7 + y) as u8, (y / 9) as u8, (x ^ y) as u8])));
    t
}

/// A film from a mapped file that goes: what was shown stays right, then the words.
#[test]
fn a_film_whose_drive_goes() {
    use dfv_engine::anim;
    drives::pretend();
    let dir = Scratch::new("film");
    let never = std::sync::atomic::AtomicI32::new(0);
    let mut films = 0;
    for file in long_ones() {
        let Ok(Some(kind)) = dfv_engine::identify(&file) else { continue };
        let frames = |path: &Path| -> Result<Vec<Vec<u8>>, (usize, Error)> {
            let Some(mut film) = anim::open(path, kind, BUDGET).map_err(|e| (0, e))? else { return Ok(Vec::new()) };
            let mut all = Vec::new();
            loop {
                match film.next(&never) {
                    Ok(Some(_)) => all.push(film.canvas().to_vec()),
                    Ok(None) => return Ok(all),
                    Err(e) => return Err((all.len(), e)),
                }
            }
        };
        let Ok(sound) = frames(&file) else { continue };
        if sound.len() < 2 {
            continue;
        }
        films += 1;
        let half = fs::metadata(&file).unwrap().len() / 8192 * 4096;
        match frames(&dir.put(&format!("{films}/lost{half}"), &file)) {
            Err((n, e)) => assert!(went(&e) && n < sound.len(), "{}: after {n}: {e:?}", file.display()),
            Ok(got) => assert!(got == sound, "{}", file.display()),
        }
        assert!(frames(&dir.put(&format!("{films}/stick"), &file)).unwrap() == sound);
    }
    println!("{films} films");
    assert!(films > 3);
}
