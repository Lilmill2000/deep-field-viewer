//! Damaged HEIC files (PHASE6_DESIGN 5.1, P6-F11), through every decoder there is
//! here but Windows' own, which isn't this program's to test: no panic, no loop,
//! and no more memory than a sound file of the size takes. A test binary of its
//! own: it measures the process's memory.
//!
//! 300 files; DFV_DAMAGED says how many others. Made from the streams of
//! `heic_streams/` and, where the benchmark's pictures are, the 10-bit samples.
#![cfg(any(windows, target_os = "linux"))]

#[cfg_attr(windows, path = "common/job.rs")]
#[cfg_attr(not(windows), path = "common/job_linux.rs")]
mod job;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use dfv_engine::small::heic_strips::heic_rows;
use dfv_engine::small::heif::heic_own;
use dfv_engine::small::hevc_decoder::{roads, Format};

struct Random(u32);

impl Random {
    fn next(&mut self, below: usize) -> usize {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 8) as usize % below
    }
}

#[test]
fn damaged_files_end_in_words() {
    #[cfg(windows)]
    dfv_engine::small::hevc_decoder::windows_decoder_missing(true);
    #[cfg(windows)]
    let _ = heic_own(include_bytes!("heic_streams/plain.heic"), 1, true); // (That finds it out.)
    if roads(&[Format::PLAIN]).is_empty() {
        eprintln!("no decoder of ours here: skipped");
        return;
    }
    let mut whole: Vec<Vec<u8>> = [&include_bytes!("heic_streams/plain.heic")[..], include_bytes!("heic_streams/deep.heic"), include_bytes!("heic_streams/tiles.heic"), include_bytes!("heic_streams/two.heics")].map(<[u8]>::to_vec).into();
    let data = std::env::var_os("DFV_BENCH_DATA").map(PathBuf::from);
    let data = data.unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../dfv-bench-data"));
    whole.extend(["p3_10bit_grid", "pq_10bit", "p3_10bit"].iter().filter_map(|n| std::fs::read(data.join(format!("heic10/{n}.heic"))).ok()));
    for w in &whole {
        heic_own(w, 2, true).unwrap().expect("sound before it is damaged");
    }
    // (Of the largest sound one, with what the allocator keeps.)
    let sound = job::peak();
    let n: usize = std::env::var("DFV_DAMAGED").ok().and_then(|n| n.parse().ok()).unwrap_or(300);
    let mut random = Random(24);
    let (mut read, mut slowest) = (0, Duration::ZERO);
    let started = Instant::now();
    for i in 0..n {
        let mut file = whole[i % whole.len()].clone();
        let len = file.len();
        match random.next(4) {
            // The boxes, the coded data, the end cut off, a stretch gone.
            0 => (0..1 + random.next(3)).for_each(|_| file[random.next(900.min(len))] = random.next(256) as u8),
            1 => (0..1 + random.next(8)).for_each(|_| file[len / 2 + random.next(len - len / 2)] ^= 1 << random.next(8)),
            2 => file.truncate(random.next(len)),
            _ => {
                let at = random.next(len);
                file.drain(at..len.min(at + 1 + random.next(200)));
            }
        }
        let one = Instant::now();
        let whole = heic_own(&file, 1 + i % 3, true).unwrap();
        read += usize::from(whole.is_ok());
        // (By rows too it ends, and what is read is the same.)
        if let (Ok(whole), Some(Ok(rows))) = (&whole, heic_rows(&file, 1 + i % 3, 1, 32)) {
            assert!(*whole == rows, "{i}");
        }
        slowest = slowest.max(one.elapsed());
    }
    let more = job::peak().saturating_sub(sound) >> 20;
    eprintln!("{n} files in {:?}: {read} read all the same, the slowest in {slowest:?}; at most {more} MB more than sound ones ({} MB)", started.elapsed(), sound >> 20);
    assert!(slowest < Duration::from_secs(5), "{slowest:?}");
    assert!(more <= 64, "{more} MB");
}
