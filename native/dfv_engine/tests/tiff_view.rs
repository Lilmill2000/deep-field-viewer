//! P4-8 (PHASE4_DESIGN 6.1, 6.2): an uncompressed 8-bit RGB TIFF shown
//! straight from its mapping (`Plan::View`), and strips and tiles read with
//! positional reads.
//!
//! - The view's frame is the file's bytes: the same pixels as the frame a
//!   load copies them into, and as the raw path's plain reads (the road
//!   taken when another program has the file open to write).
//! - Releasing a view's rows from the working set leaves its bytes as they
//!   are; the file can't be opened to write while the view is held, and can
//!   once it is gone.
//! - What is not the frame's samples already (grey, alpha, 16-bit) is not a view.
//! - Strips and tiles give the same pixels read by position, mapped, and
//!   mapped with each piece let go once decoded (`DFV_TIFF_READS`), and the
//!   size rule is the smaller of RAM_SHARE of free memory and 1 GiB.

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use dfv_engine::tiff::{reads_by_position, HOW_RAW, POSITIONAL_FROM, RELEASE_PIECES_FROM};
use dfv_engine::{Budget, Frame, Store};

const PLENTY: Budget = Budget { ram: 64 << 30, workers: 4 };

/// Tests that set `DFV_TIFF_READS` take this first (the variable is the process's).
static ENV: Mutex<()> = Mutex::new(());

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("dfv_tiff_view_{}_{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A little-endian classic TIFF: header, the pieces' bytes, then one IFD
/// with `tags` (code, type, values) plus the offsets and counts (LONG
/// arrays under `offsets_tag` and its counts tag).
fn tiff_le(pieces: &[Vec<u8>], offsets_tag: u16, tags: &[(u16, u16, Vec<u32>)]) -> Vec<u8> {
    let mut f = b"II*\0\0\0\0\0".to_vec();
    let mut offsets = Vec::new();
    for p in pieces {
        offsets.push(f.len() as u32);
        f.extend_from_slice(p);
    }
    let counts: Vec<u32> = pieces.iter().map(|p| p.len() as u32).collect();
    let counts_tag = if offsets_tag == 324 { 325 } else { 279 };
    let mut all: Vec<(u16, u16, Vec<u32>)> = tags.to_vec();
    all.push((offsets_tag, 4, offsets));
    all.push((counts_tag, 4, counts));
    all.sort_by_key(|t| t.0);
    if f.len() % 2 == 1 {
        f.push(0);
    }
    let mut fields = Vec::new();
    for (code, typ, values) in &all {
        let each = if *typ == 3 { 2 } else { 4 };
        let mut bytes = Vec::new();
        for v in values {
            if each == 2 {
                bytes.extend_from_slice(&(*v as u16).to_le_bytes());
            } else {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
        }
        let field = if bytes.len() <= 4 {
            bytes.resize(4, 0);
            bytes
        } else {
            let at = f.len() as u32;
            f.extend_from_slice(&bytes);
            if f.len() % 2 == 1 {
                f.push(0);
            }
            at.to_le_bytes().to_vec()
        };
        fields.push((*code, *typ, values.len() as u32, field));
    }
    let ifd = f.len() as u32;
    f[4..8].copy_from_slice(&ifd.to_le_bytes());
    f.extend_from_slice(&(fields.len() as u16).to_le_bytes());
    for (code, typ, count, field) in fields {
        f.extend_from_slice(&code.to_le_bytes());
        f.extend_from_slice(&typ.to_le_bytes());
        f.extend_from_slice(&count.to_le_bytes());
        f.extend_from_slice(&field);
    }
    f.extend_from_slice(&0u32.to_le_bytes());
    f
}

fn tags(w: u32, h: u32, bits: Vec<u32>, photometric: u32, compression: u32) -> Vec<(u16, u16, Vec<u32>)> {
    let spp = bits.len() as u32;
    let mut t = vec![
        (256, 4, vec![w]),
        (257, 4, vec![h]),
        (258, 3, bits),
        (259, 3, vec![compression]),
        (262, 3, vec![photometric]),
        (277, 3, vec![spp]),
    ];
    if spp == 4 {
        t.push((338, 3, vec![2])); // ExtraSamples: unassociated alpha
    }
    t
}

fn pattern(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 13 % 251) as u8).collect()
}

/// An uncompressed 8-bit RGB picture in one strip (odd sizes: rows that
/// don't fall on pages, a last band shorter than the others).
fn rgb_file(dir: &Path, w: u32, h: u32) -> (PathBuf, Vec<u8>) {
    let px = pattern((w * h * 3) as usize);
    let mut t = tags(w, h, vec![8, 8, 8], 2, 1);
    t.push((278, 4, vec![h]));
    let path = dir.join(format!("rgb_{w}x{h}.tif"));
    fs::write(&path, tiff_le(&[px.clone()], 273, &t)).unwrap();
    (path, px)
}

fn frame_bytes(frame: &Frame) -> Vec<u8> {
    // SAFETY: the loads into these frames have ended.
    unsafe { frame.rows_shared() }.to_vec()
}

/// Open and load `path` into the store's own frame (`Store::frame`).
fn load_own(path: &Path) -> (Store, Frame) {
    let store = Store::open(path, PLENTY).unwrap();
    let frame = store.frame().unwrap();
    store.load(&frame).unwrap();
    (store, frame)
}

/// Open and load `path` into a frame of its own (a copy).
fn load_copy(path: &Path) -> Vec<u8> {
    let store = Store::open(path, PLENTY).unwrap();
    let (frame, _) = store.load_frame().unwrap();
    frame_bytes(&frame)
}

#[test]
fn the_view_is_the_file_and_has_the_raw_paths_pixels() {
    let dir = Scratch::new("view");
    let (path, px) = rgb_file(&dir.0, 1001, 350); // over 1 MB: Linux and macOS read what is smaller
    // The raw path's plain reads (another program has the file open to
    // write, so it can't be held for a view): the file's pixels. (The other
    // systems hold nothing: there it is a view all the same.)
    #[cfg(windows)]
    {
        let _writer = OpenOptions::new().read(true).write(true).open(&path).unwrap();
        let (store, frame) = load_own(&path);
        assert!(!frame.is_view(), "a file open to write elsewhere is read, not viewed");
        assert_eq!(store.header().how, HOW_RAW);
        assert_eq!(frame_bytes(&frame), px);
    }
    let (store, frame) = load_own(&path);
    assert!(frame.is_view(), "an uncompressed RGB TIFF is shown from its mapping");
    assert_eq!(store.header().how, HOW_RAW);
    let st = store.status();
    assert!(st.done() && st.error().is_none());
    assert_eq!(st.bands_left(), 0);
    assert!((0..st.bands()).all(|b| st.band_done(b)));
    assert_eq!(frame.ready_rows(st, 0, 350).unwrap(), &px[..]);
    assert_eq!(frame_bytes(&frame), px);
    // Loaded into a frame of its own: the same bytes, copied.
    assert_eq!(load_copy(&path), px);
    // A view can't be written to: no row is handed out.
    use dfv_engine::RowSink;
    assert!(frame.direct(0, 1).is_none());
    assert!(frame.put(0, &px[..1001 * 3], 1001 * 3).is_err());
}

#[test]
fn releasing_rows_keeps_the_bytes_and_the_file_is_held_while_shown() {
    let dir = Scratch::new("release");
    let (path, px) = rgb_file(&dir.0, 2000, 700); // 4.2 MB: many pages
    let (_store, frame) = load_own(&path);
    assert!(frame.is_view());
    frame.release_rows(0, 700);
    frame.keep_only(10, 300);
    frame.keep_only(200, 650);
    frame.keep_only(0, 0);
    frame.release_rows(699, 700);
    frame.release_rows(5, 5);
    assert_eq!(frame_bytes(&frame), px);
    // Shown: on Windows no other program can open it to write (and so save over it).
    assert_eq!(OpenOptions::new().write(true).open(&path).is_err(), cfg!(windows));
    let copy = Frame::new(4, 4).unwrap();
    copy.release_rows(0, 4); // not a view: nothing happens
    copy.keep_only(0, 4);
    drop(frame);
    drop(_store);
    // Let go: it can be written again.
    let f = OpenOptions::new().write(true).open(&path).unwrap();
    f.set_len(10).unwrap();
}

#[test]
fn what_is_not_the_frames_samples_is_not_a_view() {
    let dir = Scratch::new("not");
    let cases: [(&str, Vec<u32>, u32); 3] =
        [("grey", vec![8], 1), ("rgba", vec![8, 8, 8, 8], 2), ("rgb16", vec![16, 16, 16], 2)];
    for (name, bits, photometric) in cases {
        let (w, h) = (37u32, 29u32);
        let bytes = bits.iter().map(|b| b / 8).sum::<u32>();
        let mut t = tags(w, h, bits, photometric, 1);
        t.push((278, 4, vec![h]));
        let path = dir.0.join(format!("{name}.tif"));
        fs::write(&path, tiff_le(&[pattern((w * h * bytes) as usize)], 273, &t)).unwrap();
        let (_store, frame) = load_own(&path);
        assert!(!frame.is_view(), "{name}");
    }
}

#[test]
fn strips_and_tiles_read_by_position_equal_the_mapped_ones() {
    let _env = ENV.lock().unwrap_or_else(|p| p.into_inner());
    let dir = Scratch::new("reads");
    let (w, h) = (300u32, 270u32);
    let px = pattern((w * h * 3) as usize);
    let row = (w * 3) as usize;
    // PackBits strips of 7 rows, literal runs only.
    let packbits = |data: &[u8]| -> Vec<u8> {
        let mut out = Vec::new();
        for run in data.chunks(128) {
            out.push((run.len() - 1) as u8);
            out.extend_from_slice(run);
        }
        out
    };
    let strips: Vec<Vec<u8>> = px.chunks(7 * row).map(packbits).collect();
    let mut t = tags(w, h, vec![8, 8, 8], 2, 32773);
    t.push((278, 4, vec![7]));
    let strip_file = dir.0.join("strips.tif");
    fs::write(&strip_file, tiff_le(&strips, 273, &t)).unwrap();
    // Uncompressed 64 x 48 tiles (the right and bottom ones padded).
    let (tw, th) = (64u32, 48u32);
    let mut tiles = Vec::new();
    for ty in 0..h.div_ceil(th) {
        for tx in 0..w.div_ceil(tw) {
            let mut tile = vec![0u8; (tw * th * 3) as usize];
            for y in 0..th {
                for x in 0..tw {
                    let (iy, ix) = (ty * th + y, tx * tw + x);
                    if iy < h && ix < w {
                        let s = ((iy * w + ix) * 3) as usize;
                        let d = ((y * tw + x) * 3) as usize;
                        tile[d..d + 3].copy_from_slice(&px[s..s + 3]);
                    }
                }
            }
            tiles.push(tile);
        }
    }
    let mut t = tags(w, h, vec![8, 8, 8], 2, 1);
    t.push((322, 4, vec![tw]));
    t.push((323, 4, vec![th]));
    let tile_file = dir.0.join("tiles.tif");
    fs::write(&tile_file, tiff_le(&tiles, 324, &t)).unwrap();
    for file in [&strip_file, &tile_file] {
        let mut got = Vec::new();
        for road in ["map", "read", "release"] {
            std::env::set_var("DFV_TIFF_READS", road);
            let store = Store::open(file, PLENTY).unwrap();
            let s = store.scratch();
            let (frame, _) = store.load_frame().unwrap();
            got.push((road, s, frame_bytes(&frame)));
        }
        std::env::remove_var("DFV_TIFF_READS");
        for (road, _, bytes) in &got {
            assert!(bytes == &px, "{}: {road}", file.display());
        }
        // Read by position, each task's piece buffer counts as its scratch.
        assert!(got[1].1 > got[0].1, "{}", file.display());
    }
    // A file cut inside its pieces: the same answer either way.
    let data = fs::read(&strip_file).unwrap();
    let cut = dir.0.join("cut.tif");
    let mut c = data.clone();
    c.truncate(data.len() / 2);
    fs::write(&cut, &c).unwrap();
    let mut answers = Vec::new();
    for road in ["map", "read", "release"] {
        std::env::set_var("DFV_TIFF_READS", road);
        answers.push(match Store::open(&cut, PLENTY) {
            Ok(s) => match s.load_frame() {
                Ok(_) => "loaded".to_string(),
                Err(e) => format!("{:?}: {}", e.kind, e.reason),
            },
            Err(e) => format!("{:?}: {}", e.kind, e.reason),
        });
    }
    std::env::remove_var("DFV_TIFF_READS");
    assert_eq!(answers[0], answers[1]);
    assert_eq!(answers[0], answers[2]);
}

#[test]
fn the_size_rule_is_the_smaller_of_the_share_and_a_gib() {
    assert_eq!(POSITIONAL_FROM, 1 << 30);
    assert_eq!(RELEASE_PIECES_FROM, 1 << 20);
    let gb = 1u64 << 30;
    // Plenty of free memory: above 1 GiB.
    assert!(!reads_by_position(gb, 64 * gb));
    assert!(reads_by_position(gb + 1, 64 * gb));
    // Little free memory: above 0.6 of it.
    assert!(!reads_by_position(600_000_000, 1_000_000_000));
    assert!(reads_by_position(600_000_001, 1_000_000_000));
}
