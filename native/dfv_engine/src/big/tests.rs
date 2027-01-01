//! Every fixture of the kinds read here, a few rows at a time and in any order,
//! against the picture its ordinary reader gives whole.

use std::collections::BTreeMap;
use std::path::PathBuf;

use super::*;
use crate::store::Plan;

#[path = "made.rs"]
mod made;

const MUCH: Budget = Budget { ram: 8 << 30, workers: 2 };

/// Read otherwise than by the ordinary reader.
const OTHERWISE: [&str; 10] = [
    // The first rows are as one reader takes them. The ordinary ones give up over
    // a later one, or over what isn't a row, and another reads the picture.
    "_index_past",
    "_row_over",
    "gif_eoi_",
    "dds_cube_mips_over",
    "dds_depth_",
    // Damaged: what there is, but other pixels past the damage, or other words.
    "pcx_cut",
    "pcx_rle_cross",
    "jpeg_cmyk",
    // Only Windows' codec takes them, and shows noise.
    "jxr_junk_pixels",
    "jxr_nch9a_uint16",
];

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures")
}

/// The rows of a picture turned as `turn` says (EXIF's), and its size.
fn turned(px: &[u8], (w, h): (usize, usize), turn: u8) -> (Vec<u8>, (u32, u32)) {
    let (ow, oh) = upright_size(turn, w as u32, h as u32);
    let mut out = Vec::with_capacity(px.len());
    for y in 0..oh as usize {
        for x in 0..ow as usize {
            let (sx, sy) = match turn {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (y, h - 1 - x),
                7 => (w - 1 - y, h - 1 - x),
                8 => (w - 1 - y, x),
                _ => (x, y),
            };
            out.extend_from_slice(&px[(sy * w + sx) * 3..][..3]);
        }
    }
    (out, (ow, oh))
}

fn big(path: &Path, kind: Kind, rows: usize) -> Option<(Big, String)> {
    big_turned(path, kind, rows).map(|(big, how, _)| (big, how))
}

fn big_turned(path: &Path, kind: Kind, rows: usize) -> Option<(Big, String, u8)> {
    let data = Arc::new(Mapped::open(path, MUCH.ram, "picture").ok()?);
    let len = data.len();
    let found = find(kind, &Source { file: path.to_path_buf(), data, ram: MUCH.ram, asked: true, threads: 4, no: Cell::new(None), refused: Cell::new(None) })?;
    let band = found.unit.next_multiple_of(8);
    let piece = (rows / found.unit * found.unit).clamp(found.unit, band);
    let Found { rows, order, width, height, start, how, turn, .. } = found;
    Some((Big { rows, order, width, height, band, piece, marks: Marks(len, Arc::new(Mutex::new(vec![start]))), front: Mutex::new(()) }, how, turn))
}

/// The picture as stored, and what reading it says.
fn whole(path: &Path, kind: Kind) -> Option<(Header, Vec<u8>, Option<String>)> {
    let (h, plan) = crate::planner::plan(path, Some(kind), MUCH).ok()?;
    let Plan::Whole { decode, .. } = plan else { return None };
    let (w, rows) = h.stored_size();
    let mut out = vec![0; w as usize * rows as usize * 3];
    let warning = decode.decode(&mut out, &AtomicI32::new(0), 2).ok()?;
    let how = decode.how().unwrap_or(h.how.clone());
    Some((Header { how, ..h }, out, warning))
}

#[test]
fn a_second_reader_goes_by_the_marks_of_the_first() {
    let path = fixtures().join("tga_rgb_rle.tga");
    let (first, _) = big(&path, Kind::Tga, 3).unwrap();
    let (mut second, _) = big(&path, Kind::Tga, 3).unwrap();
    let last = |b: &Big| {
        let (y0, row) = ((b.bands() - 1) * b.band, b.width * 3);
        let mut out = vec![0; (b.height - y0) * row];
        b.fill(&mut out, row, y0 as u32, b.height as u32).unwrap();
        b.fill(&mut vec![0; b.band * row], row, 0, b.band as u32).unwrap();
        out
    };
    let want = last(&first);
    let n = lock(&first.marks.1).len();
    assert!(n > 1);
    second.go_by(&first.marks().unwrap());
    assert_eq!(lock(&second.marks.1).len(), n);
    assert!(last(&second) == want);
    // Another file's aren't taken.
    let (mut third, _) = big(&path, Kind::Tga, 3).unwrap();
    third.go_by(&Marks(1, first.marks.1.clone()));
    assert_eq!(lock(&third.marks.1).len(), 1);
}

#[test]
fn rows_are_those_of_the_whole_picture() {
    rows_of_all_in(&fixtures());
    // (Others, to be looked into.)
    if let Some(more) = std::env::var_os("DFV_BIG_MORE") {
        rows_of_all_in(Path::new(&more));
    }
}

/// Of the pictures in `folder`: how many of a kind were read by rows, and which weren't.
fn rows_of_all_in(folder: &Path) -> BTreeMap<String, (usize, Vec<String>)> {
    let mut read: BTreeMap<String, (usize, Vec<String>)> = BTreeMap::new();
    let mut wrong = Vec::new();
    for entry in std::fs::read_dir(folder).expect("the fixtures").flatten() {
        let path = entry.path();
        let Ok(Some(kind)) = crate::sniff::identify(&path) else { continue };
        if !KINDS.contains(&kind) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((h, want, warning)) = whole(&path, kind) else { continue };
        let of = read.entry(format!("{kind:?}")).or_default();
        let Some((big, how, turn)) = big_turned(&path, kind, 3) else {
            of.1.push(name);
            continue;
        };
        of.0 += 1;
        let row = big.width * 3;
        let but = OTHERWISE.iter().any(|n| name.contains(n)) && (!name.starts_with("jpeg_cmyk") || warning.is_some());
        // (Some ordinary readers turn the picture themselves.)
        let turn = if h.turn == turn { 1 } else { turn };
        if upright_size(turn, big.width as u32, big.height as u32) != h.stored_size() || (how != h.how && !but) {
            wrong.push(format!("{name}: {} x {} {how}, not {:?} {}", big.width, big.height, h.stored_size(), h.how));
            continue;
        }
        // (The last band first, so that the file is gone through for it.)
        let mut got = vec![0u8; want.len()];
        let n = big.bands();
        for b in (0..n).rev().chain(0..n) {
            let (y0, y1) = (b * big.band, (b * big.band + big.band).min(big.height));
            let filled = big.fill(&mut got[y0 * row..y1 * row], row, y0 as u32, y1 as u32);
            if let Err(e) = filled.or_else(|e| if but { Ok(()) } else { Err(e) }) {
                wrong.push(format!("{name}: band {b}: {}", e.reason));
                break;
            }
        }
        if but {
            continue;
        }
        let (got, _) = turned(&got, (big.width, big.height), turn);
        // (libjxl's dither for 8 bits lies the other way round when it turns the picture.)
        let near = turn > 1 && kind == Kind::JpegXl && got.iter().zip(&want).all(|(a, b)| a.abs_diff(*b) <= 1);
        if got != want && !near {
            let at = got.iter().zip(&want).position(|(a, b)| a != b).unwrap();
            wrong.push(format!("{name}: row {} column {}: {} not {} ({} differ; {warning:?})", at / row, at % row / 3, got[at], want[at], got.iter().zip(&want).filter(|(a, b)| a != b).count()));
        } else if warning != big.warning() {
            wrong.push(format!("{name}: says {:?}, not {warning:?}", big.warning()));
        }
    }
    for (kind, (n, left)) in &read {
        println!("{kind}: {n} read, {} left to the ordinary reader: {}", left.len(), left.join(" "));
    }
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    read
}

/// Whether `path` is read by its rows with each of `rams`, by a PC of so many threads.
fn taken(path: &Path, kind: Kind, threads: usize, rams: impl Iterator<Item = u64>) -> Vec<bool> {
    let data = Arc::new(Mapped::open(path, MUCH.ram, "picture").unwrap());
    rams.map(|ram| {
        let from = Source { file: path.to_path_buf(), data: data.clone(), ram, asked: true, threads, no: Cell::new(None), refused: Cell::new(None) };
        // (As `plan` asks for the room.)
        find(kind, &from).is_some_and(|f| from.room(f.width, f.height, f.unit, f.bytes).is_some())
    })
    .collect()
}

/// More memory never refuses what less has read, and more threads neither.
#[test]
fn whatever_opens_with_some_memory_opens_with_more() {
    let d = std::env::temp_dir().join(format!("dfv-big-ways-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let px = made::picture();
    std::fs::write(d.join("lossless.jxl"), made::jxl(&px, None, &[(0, 1)])).unwrap();
    std::fs::write(d.join("lossy.jxl"), made::jxl(&px, Some(1.0), &[(0, 3)])).unwrap();
    std::fs::write(d.join("tiles.dng"), made::dng(&px, false, (256, 128), 1)).unwrap();
    std::fs::write(d.join("plain.dng"), made::dng(&px, false, (made::W, made::H), 1)).unwrap();
    std::fs::write(d.join("three.dng"), made::dng(&px, true, (256, 256), 1)).unwrap();
    // (Steps of 100 KB: less than what whole bytes a pixel add, 140 KB for 128 rows.)
    let rams = || (0..1800u64).map(|i| i * 100_000);
    for (name, kind) in [("lossless.jxl", Kind::JpegXl), ("lossy.jxl", Kind::JpegXl), ("tiles.dng", Kind::Raw), ("plain.dng", Kind::Raw), ("three.dng", Kind::Raw)] {
        let least = [1, 2, 16].map(|threads| {
            let got = taken(&d.join(name), kind, threads, rams());
            let first = got.iter().position(|&t| t).unwrap_or_else(|| panic!("{name}: never with {threads} threads"));
            assert!(first > 0, "{name}: with no memory");
            let not: Vec<usize> = (first..got.len()).filter(|&i| !got[i]).collect();
            assert!(not.is_empty(), "{name}, {threads} threads: read from {first} x 100 KB on, but not at {not:?}");
            first
        });
        assert!(least.iter().all(|&l| l == least[0]), "{name}: 1, 2 and 16 threads need {least:?} x 100 KB");
    }
    std::fs::remove_dir_all(&d).unwrap();
}

/// What has more frames says so by its rows too: a save as one picture has its note then.
#[test]
fn the_rows_of_a_first_frame_are_said_to_be_one() {
    let mut moving = 0;
    for (name, kind) in [("moving_parts.gif", Kind::Gif), ("moving_opaque.webp", Kind::Webp), ("moving_lossless.webp", Kind::Webp), ("jxl_lossless_groups.jxl", Kind::JpegXl), ("gif_photo.gif", Kind::Gif)] {
        let path = fixtures().join(name);
        let still = !name.starts_with("moving");
        if !path.exists() {
            println!("{name}: not there");
            continue;
        }
        let (whole, _) = crate::planner::plan(&path, Some(kind), MUCH).unwrap();
        assert_eq!(whole.moves, !still, "{name}");
        let Some((rows, _)) = plan(&path, kind, MUCH, true).unwrap() else {
            println!("{name}: not by rows");
            continue;
        };
        assert_eq!(rows.moves, whole.moves, "{name}");
        moving += rows.moves as usize;
    }
    let path = std::env::temp_dir().join(format!("dfv-big-film-{}.jxl", std::process::id()));
    std::fs::write(&path, made::film()).unwrap();
    let rows = plan(&path, Kind::JpegXl, MUCH, true).unwrap().expect("by rows");
    assert!(rows.0.moves);
    drop(rows);
    std::fs::remove_file(&path).unwrap();
    assert!(moving >= 3, "{moving}");
}

/// One whose rows can't be had is refused with all that it takes, not with the frame alone.
#[test]
fn a_picture_that_needs_all_of_itself_says_how_much() {
    let path = std::env::temp_dir().join(format!("dfv-big-squeezed-{}.jxl", std::process::id()));
    std::fs::write(&path, made::jxl(&made::picture(), None, &[(0, 3), (16, 1)])).unwrap();
    let e = crate::planner::plan(&path, Some(Kind::JpegXl), Budget { ram: 4 << 20, workers: 2 }).err().expect("refused");
    std::fs::remove_file(&path).unwrap();
    let takes = made::W as f64 * made::H as f64 * 24.0;
    assert_eq!((e.kind, e.reason), (crate::error::ErrorKind::TooBig, messages::unpacked_whole(made::W as u64, made::H as u64, takes, 4.0 * 1048576.0)));
}

/// Camera RAWs and JPEG XLs of more parts than the fixtures have, and of sorts that no
/// writer of theirs makes.
#[test]
fn rows_of_pictures_made_here() {
    let d = std::env::temp_dir().join(format!("dfv-big-made-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let px = made::picture();
    let (w, h) = (made::W, made::H);
    for (name, colours, piece, turn) in [
        ("plain", false, (w, h), 1),
        ("strips", false, (w, 40), 1),
        ("tiles", false, (256, 256), 1),
        ("turned", false, (256, 128), 6),
        ("three", true, (256, 256), 8),
    ] {
        std::fs::write(d.join(format!("{name}.dng")), made::dng(&px, colours, piece, turn)).unwrap();
    }
    // (Effort, and the options of encode.h: squeezed, progressive, coded as without loss.)
    let sorts: [(&str, Option<f32>, &[(i32, i64)]); 9] = [
        ("lossless", None, &[(0, 3)]),
        ("letters", None, &[(0, 7)]),
        ("squeezed", None, &[(0, 3), (16, 1)]),
        ("lossy", Some(1.0), &[(0, 5)]),
        ("lossy_letters", Some(1.0), &[(0, 7)]),
        ("in_passes", Some(1.0), &[(0, 5), (17, 1)]),
        ("in_steps", Some(1.0), &[(0, 5), (18, 1)]),
        ("coarse_first", Some(1.0), &[(0, 5), (19, 1)]),
        ("lossy_whole", Some(1.0), &[(0, 5), (11, 1)]),
    ];
    // (The codestream in one piece, and in several boxes, as a writer leaves it that goes by parts.)
    let boxed = [("lossless_boxes", None, sorts[0].2), ("lossy_boxes", Some(1.0), sorts[3].2)];
    for (name, distance, options) in sorts.into_iter().chain(boxed) {
        let path = d.join(format!("{name}.jxl"));
        let code = made::jxl(&px, distance, options);
        std::fs::write(&path, if name.ends_with("_boxes") { made::in_boxes(&code, 3) } else { code }).unwrap();
        let (_, got, warning) = whole(&path, Kind::JpegXl).unwrap_or_else(|| panic!("{name}.jxl isn't read"));
        let far = got.iter().zip(&px).map(|(a, b)| a.abs_diff(*b)).max();
        assert!(warning.is_none() && far <= Some(if distance.is_some() { 60 } else { 0 }), "{name}.jxl: {far:?} {warning:?}");
    }
    let read = rows_of_all_in(&d);
    assert_eq!(read["Raw"], (5, vec![]));
    let mut left = read["JpegXl"].1.clone();
    left.sort();
    assert_eq!(left, ["lossy_whole.jxl", "squeezed.jxl"]);
    std::fs::remove_dir_all(&d).unwrap();
}
