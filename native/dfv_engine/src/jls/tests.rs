//! Every bit of make_jls.py's files against the samples CharLS, or the script's
//! own encoder, has for them; and the writer's rows read back. (What is shown of
//! the files, and what becomes of damaged ones: tests/jls.rs.)

use super::coding::Coding;
use super::write::Writer;
use super::*;

/// The numbers of xorshift, the same at every run.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 8) % n as u64) as usize
    }
}

/// All samples of a file; `newest`: read by what is made for new CPUs, if this
/// is one.
fn samples(data: &[u8], newest: bool) -> (Frame, Vec<u16>) {
    let mut walk = Walk::new();
    let mut all = Vec::new();
    while let Some(said) = walk.next_scan(data).unwrap() {
        let Frame { width, height, ref names, .. } = *walk.frame.as_ref().unwrap();
        all.resize(width * height * names.len(), 0);
        let runs = if said.restart > 0 { head::runs(data, said.at, 1, height.div_ceil(said.restart)) } else { vec![said.at] };
        let tables = Tables::new(said.coding).unwrap();
        let mut scan = Scan::new(said.coding, said.mixed, said.parts.len(), width, said.at).unwrap();
        scan.ready().unwrap();
        if !newest {
            scan = scan.for_old_cpus();
        }
        for y in 0..height {
            if said.restart > 0 && y % said.restart == 0 {
                scan.restart(runs[y / said.restart]);
            }
            scan.row(data, &tables).unwrap();
            for (i, (part, _)) in said.parts.iter().enumerate() {
                let (row, step) = scan.part(i);
                for (x, &v) in row.iter().step_by(step).enumerate() {
                    all[(y * width + x) * names.len() + part] = v;
                }
            }
        }
    }
    (walk.frame.unwrap(), all)
}

#[test]
fn every_sample_of_many_files() {
    let dir = std::env::var_os("DFV_FIXTURES").map(std::path::PathBuf::from);
    let dir = dir.unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures"));
    let all = std::fs::read(dir.join("jls_many.bin")).expect("run tests/fixtures/make.py first");
    let (mut rest, mut files) = (&all[..], 0);
    while !rest.is_empty() {
        let (head, more) = rest.split_at(24);
        let [name, file, w, h, parts, depth] =
            std::array::from_fn(|i| u32::from_le_bytes(head[4 * i..][..4].try_into().unwrap()) as usize);
        let (name, more) = more.split_at(name);
        let (file, more) = more.split_at(file);
        let (want, more) = more.split_at(w * h * parts * 2);
        let name = String::from_utf8_lossy(name);
        for newest in [false, true] {
            let (frame, got) = samples(file, newest);
            assert_eq!((frame.width, frame.height, frame.names.len(), frame.depth), (w, h, parts, depth as u32), "{name}");
            let differs = got.iter().zip(want.as_chunks::<2>().0).position(|(v, two)| *v != u16::from_le_bytes(*two));
            assert_eq!(differs, None, "{name} (for new CPUs: {newest})");
        }
        // As a DICOM has them read: all at once, of a byte or two.
        for bytes in if depth > 8 { 2..=2 } else { 1..=2 } {
            let mut out = vec![7; w * h * parts * bytes];
            assert_eq!(crate::jls::samples(file, (w, h), parts, &mut out), Ok(true), "{name}");
            let read = |i: usize| if bytes == 1 { [out[i], 0] } else { [out[2 * i], out[2 * i + 1]] };
            assert!(want.as_chunks::<2>().0.iter().enumerate().all(|(i, two)| read(i) == *two), "{name}, {bytes}");
            assert!(crate::jls::samples(file, (w + 1, h), parts, &mut vec![0; (w + 1) * h * parts * bytes]).is_err());
        }
        (rest, files) = (more, files + 1);
    }
    println!("{files} files");
    assert!(files >= 300);
}

fn there_and_back(most: i32, w: usize, rows: &[Vec<u16>], newest: bool) {
    let mut writer = Writer::new(most, w).unwrap();
    if !newest {
        writer = writer.for_old_cpus();
    }
    let mut bytes = Vec::new();
    for row in rows {
        writer.row(&mut bytes, &|to| to.copy_from_slice(row)).unwrap();
    }
    writer.end(&mut bytes).unwrap();
    // (A marker is never part of a scan.)
    assert!(bytes.windows(2).all(|two| two[0] != 0xFF || two[1] < 0x80) && bytes.last() != Some(&0xFF));
    let coding = Coding::new(most, 0);
    let mut scan = Scan::new(coding, scan::Mixed::ByLine, 1, w, 0).unwrap();
    scan.ready().unwrap();
    let tables = Tables::new(coding).unwrap();
    for (y, row) in rows.iter().enumerate() {
        scan.row(&bytes, &tables).unwrap();
        assert!(scan.part(0).0 == &row[..], "{w} wide, up to {most}: row {y}");
    }
}

/// Pictures of every grain, 1 to 3,000 wide.
#[test]
fn what_is_written_is_read() {
    let mut dice = Dice(0x9E37_79B9_7F4A_7C15);
    for i in 0..400 {
        let depth = [2, 3, 5, 8, 8, 8, 10, 12, 16, 16][i % 10];
        let (w, h) = (1 + dice.below([3, 20, 300, 3000][i % 4]), 1 + dice.below([60, 40, 30, 5][i % 4]));
        let most = (1 << depth) - 1;
        let grain = [1, 2, 5, 40, most as usize + 1][dice.below(5)];
        let mut v = dice.below(most as usize + 1);
        let mut rows: Vec<Vec<u16>> = Vec::new();
        for _ in 0..h {
            let again = !rows.is_empty() && dice.below(4) == 0;
            let row = if again {
                rows[rows.len() - 1].clone()
            } else {
                let mut left = 0;
                Vec::from_iter((0..w).map(|_| {
                    if left == 0 {
                        (v, left) = ((v + dice.below(grain)) % (most as usize + 1), dice.below([1, 3, 200][i % 3]));
                    } else {
                        left -= 1;
                    }
                    v as u16
                }))
            };
            rows.push(row);
        }
        there_and_back(most, w, &rows, i % 3 > 0);
    }
}

/// HP's changes undone, for every pair of differences.
#[test]
fn colours_come_back() {
    for depth in [8u32, 10] {
        let (all, half) = ((1 << depth) - 1, 1 << (depth - 1));
        let step = if depth == 8 { 5 } else { 31 };
        for r in (0..=all).step_by(step) {
            for g in (0..=all).step_by(step) {
                for b in (0..=all).step_by(step) {
                    let (v2, v3) = ((b - g + half) & all, (r - g + half) & all);
                    let changed = [
                        [r - g + half, g, b - g + half],
                        [r - g + half, g, b - ((r + g) >> 1) + half],
                        [g + ((v2 + v3) >> 2) - half / 2, v2, v3],
                    ];
                    for (i, v) in changed.iter().enumerate() {
                        let back = undo(i as u8 + 1, depth, v.map(|v| (v & all) as u16));
                        assert_eq!(back.map(i32::from), [r, g, b], "change {}", i + 1);
                    }
                }
            }
        }
    }
}
