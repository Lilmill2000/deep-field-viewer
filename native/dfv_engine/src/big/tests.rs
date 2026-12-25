//! Every fixture of the kinds read here, a few rows at a time and in any order,
//! against the picture its ordinary reader gives whole.

use std::collections::BTreeMap;
use std::path::PathBuf;

use super::*;
use crate::store::Plan;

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

fn big(path: &Path, kind: Kind, rows: usize) -> Option<(Big, String)> {
    let data = Arc::new(Mapped::open(path, MUCH.ram, "picture").ok()?);
    let len = data.len();
    let found = find(kind, &Source { file: path.to_path_buf(), data, ram: MUCH.ram, asked: true, short: Cell::new(None) })?;
    let band = found.unit.next_multiple_of(8);
    let piece = (rows / found.unit * found.unit).clamp(found.unit, band);
    let Found { rows, order, width, height, start, how, .. } = found;
    Some((Big { rows, order, width, height, band, piece, marks: Marks(len, Arc::new(Mutex::new(vec![start]))), front: Mutex::new(()) }, how))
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
    let mut read: BTreeMap<String, (usize, Vec<String>)> = BTreeMap::new();
    let mut wrong = Vec::new();
    for entry in std::fs::read_dir(fixtures()).expect("the fixtures").flatten() {
        let path = entry.path();
        let Ok(Some(kind)) = crate::sniff::identify(&path) else { continue };
        if !KINDS.contains(&kind) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((h, want, warning)) = whole(&path, kind) else { continue };
        let of = read.entry(format!("{kind:?}")).or_default();
        let Some((big, how)) = big(&path, kind, 3) else {
            of.1.push(name);
            continue;
        };
        of.0 += 1;
        let row = big.width * 3;
        let but = OTHERWISE.iter().any(|n| name.contains(n)) && (!name.starts_with("jpeg_cmyk") || warning.is_some());
        if (big.width as u32, big.height as u32) != h.stored_size() || (how != h.how && !but) {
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
        if got != want {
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
}
