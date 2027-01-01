//! The preview cache (PHASE3_DESIGN §6.9): the same cache as the Python app
//! (`previews.py`, `imaging.save_preview` 1983-2010, `prune_previews`
//! 1950-1980), so a picture seen in either is previewed by both.
//!
//! - Name: `sha1("{abspath}|{st_size}|{st_mtime_ns}|3000|2").jpg` in
//!   `%LOCALAPPDATA%\DeepFieldViewer\previews`, the stat taken of the
//!   `\\?\`-prefixed name from 200 code points on (`preview_cache_path`).
//!   But for a picture of which only EXIF says that it is in Adobe RGB
//!   (`colour::adobe_rgb`): 1.1.0 keeps that one as if it were sRGB, so ours has
//!   a name of its own (`path_for`), and 1.1.0's isn't shown (`kept`).
//! - Read: decoded with the engine's JPEG decoder (`read`).
//! - Write: the picture as it is shown (in sRGB), at most 3000 px on its
//!   longer side, JPEG quality 90 (4:4:4, as libvips' `jpegsave Q=90` with
//!   its automatic subsampling) by the engine's encoder, written to `.part`
//!   and renamed; then the cache is pruned (`store`, `prune`). Python's is
//!   resized by libvips (Lanczos 3) and written by libvips: the bytes differ,
//!   the purpose (a stand-in) is the same (§18 item 3).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;
use std::time::{SystemTime, UNIX_EPOCH};

use dfv_engine::budget::ram_for_an_open;
use dfv_engine::colour::adobe_rgb;
use dfv_engine::{worker_count, Budget, Header, Store};

use super::sha1;

/// Not 0: whoever shrinks a picture for its preview stops and lets it go, as its
/// memory is waited for (`Opener::wait_gone`, P6-W5).
pub static LET_GO: AtomicI32 = AtomicI32::new(0);

/// `previews.PREVIEW_MAX`: the longer side of a cached preview, px.
pub const PREVIEW_MAX: u32 = 3000;
/// `previews.PREVIEW_KIND`: 2, the picture as it is shown, in sRGB.
pub const PREVIEW_KIND: u32 = 2;
/// `imaging.PREVIEW_KEEP` and `PREVIEW_KEEP_BYTES`.
pub const KEEP: usize = 100;
pub const KEEP_BYTES: u64 = 400 << 20;
/// A `.part` older than this is left from a run that ended mid-write.
const PART_AGE_S: f64 = 600.0;

/// `previews.CACHE_DIR`: `%LOCALAPPDATA%` (else the home folder) +
/// `DeepFieldViewer\previews`; elsewhere the system's own place for it, or
/// none ("") for a user without a home. (Under `cargo test` a folder of the
/// tests': theirs never touch the user's.)
pub fn cache_dir() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join(format!("dfv-previews-{}", std::process::id()));
    }
    #[cfg(not(windows))]
    return super::os::dirs().map(|d| d.cache).unwrap_or_default();
    #[cfg(windows)]
    windows_cache_dir()
}

#[cfg(windows)]
fn windows_cache_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(home);
    base.join("DeepFieldViewer").join("previews")
}

/// `os.path.expanduser("~")` on Windows: USERPROFILE, else HOMEDRIVE + HOMEPATH.
#[cfg(windows)]
fn home() -> PathBuf {
    if let Some(p) = std::env::var_os("USERPROFILE") {
        return PathBuf::from(p);
    }
    let drive = std::env::var_os("HOMEDRIVE").unwrap_or_default();
    let path = std::env::var_os("HOMEPATH").unwrap_or_default();
    let mut d = drive;
    d.push(path);
    PathBuf::from(d)
}

/// The key `preview_cache_path` hashes: the absolute path, the file's size
/// and Python's `st_mtime_ns` on Windows, the preview size and kind.
pub fn cache_key(path: &Path) -> io::Result<String> {
    let abs = dfv_engine::paths::abspath(path);
    // Python's `key.encode("utf-8")` fails on a lone surrogate: no preview.
    let text = abs.to_str().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "a path that isn't Unicode"))?;
    let md = std::fs::metadata(dfv_engine::paths::long_path(&abs))?;
    let size = md.len();
    // `st_mtime_ns`: ns from 1970, negative before it.
    let mtime_ns = match md.modified()?.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    };
    Ok(format!("{text}|{size}|{mtime_ns}|{PREVIEW_MAX}|{PREVIEW_KIND}"))
}

/// `previews.preview_cache_path(path)`; an error when the file can't be looked at.
pub fn cache_path(path: &Path) -> io::Result<PathBuf> {
    let key = cache_key(path)?;
    #[cfg(not(windows))]
    if cache_dir().as_os_str().is_empty() {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(cache_dir().join(format!("{}.jpg", sha1::hex(key.as_bytes()))))
}

/// Where the preview of the picture `h` is written.
pub fn path_for(h: &Header) -> io::Result<PathBuf> {
    if adobe_rgb::is_of(h) { path_in_adobe_rgb(&h.path) } else { cache_path(&h.path) }
}

/// The same for a preview to be kept of what was read: None when the file is another one
/// by now, or could become one without its size and time showing it. The preview would be
/// that one's, for ever.
pub fn path_to_keep(store: &Store) -> Option<PathBuf> {
    let h = store.header();
    let at = path_for(h).ok()?;
    let written = std::fs::metadata(dfv_engine::paths::long_path(&h.path)).ok()?.modified().ok()?;
    (!store.changed() && settled(written)).then_some(at)
}

/// Whether a file written at `at` gets another time when it is written again: FAT, on
/// sticks and cards, counts in steps of two seconds, some others in whole ones.
pub fn settled(at: SystemTime) -> bool {
    let whole = at.duration_since(UNIX_EPOCH).is_ok_and(|d| d.subsec_nanos() == 0);
    // (One from days to come is another time too.)
    !whole || SystemTime::now().duration_since(at).unwrap_or_else(|e| e.duration()).as_secs() >= 2
}

fn path_in_adobe_rgb(path: &Path) -> io::Result<PathBuf> {
    Ok(cache_dir().join(format!("{}.jpg", sha1::hex(format!("{}|Adobe RGB", cache_key(path)?).as_bytes()))))
}

/// The preview kept of `path`, if its colours are right.
pub fn kept(path: &Path) -> Option<PathBuf> {
    let there = |p: io::Result<PathBuf>| p.ok().filter(|p| dfv_engine::paths::long_path(p).exists());
    // (The file is looked into only if there is one of 1.1.0's name.)
    there(path_in_adobe_rgb(path)).or_else(|| there(cache_path(path)).filter(|_| !adobe_rgb::is_of_file(path)))
}

/// A decoded preview: `w` x `h` packed RGB.
pub struct Preview {
    pub w: u32,
    pub h: u32,
    pub rgb: Vec<u8>,
}

/// Decode the preview at `cache` (a JPEG this app or the Python app wrote);
/// None when it is not there or can't be read.
pub fn read(cache: &Path) -> Option<Preview> {
    let store = Store::open(cache, Budget { ram: ram_for_an_open(), workers: worker_count() }).ok()?;
    let h = store.header();
    let (w, hh) = (h.width, h.height);
    if w == 0 || hh == 0 {
        return None;
    }
    let (frame, _) = store.load_frame().ok()?;
    if store.status().error().is_some() {
        return None;
    }
    let rgb = frame.into_vec();
    (rgb.len() == w as usize * hh as usize * 3).then_some(Preview { w, h: hh, rgb })
}

/// `save_preview`'s start: if the preview is there already, mark it as just
/// used (`os.utime`: the cache keeps the most recently used) and give false;
/// true when it is to be written.
pub fn touch_or_needed(cache: &Path) -> bool {
    let long = dfv_engine::paths::long_path(cache);
    if !long.exists() {
        return true;
    }
    let now = SystemTime::now();
    if let Ok(f) = std::fs::File::options().write(true).open(&long) {
        let _ = f.set_times(std::fs::FileTimes::new().set_accessed(now).set_modified(now));
    }
    false
}

/// The size a `w` x `h` picture is shrunk to (at most `PREVIEW_MAX` on the
/// longer side, never enlarged).
pub fn shrunk_size(w: u32, h: u32) -> (u32, u32) {
    let scale = (PREVIEW_MAX as f64 / w.max(h).max(1) as f64).min(1.0);
    if scale >= 1.0 {
        return (w, h);
    }
    (((w as f64 * scale).round() as u32).max(1), ((h as f64 * scale).round() as u32).max(1))
}

/// Shrink `w` x `h` RGB (rows `stride` apart) with Lanczos 3 (libvips'
/// `resize`'s kernel) to `shrunk_size`; a copy when it is small enough. An error
/// when `LET_GO` says so.
pub fn shrink(src: &[u8], stride: usize, w: u32, h: u32) -> Result<(Vec<u8>, u32, u32), String> {
    let (ow, oh) = shrunk_size(w, h);
    let mut out = Vec::new();
    out.try_reserve_exact(ow as usize * oh as usize * 3).map_err(|e| e.to_string())?;
    if (ow, oh) == (w, h) {
        for y in 0..h as usize {
            out.extend_from_slice(&src[y * stride..y * stride + w as usize * 3]);
        }
        return Ok((out, w, h));
    }
    out.resize(ow as usize * oh as usize * 3, 0u8);
    dfv_core::api::resize_rgb8(
        src,
        stride,
        w,
        h,
        [0.0, 0.0, w as f64, h as f64],
        &mut out,
        ow as usize * 3,
        ow,
        oh,
        0, // Lanczos 3
        0,
        2,
        &LET_GO,
    )
    .map_err(|e| e.to_string())?;
    Ok((out, ow, oh))
}

/// Write `rgb` (`w` x `h`, packed, already in sRGB) as the preview `cache`:
/// the folder made, `.part` written and renamed, then the cache pruned.
pub fn store(cache: &Path, rgb: &[u8], w: u32, h: u32) -> Result<(), String> {
    let long = dfv_engine::paths::long_path(cache);
    if let Some(dir) = long.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let mut part = long.clone().into_os_string();
    part.push(".part");
    let part = PathBuf::from(part);
    let view = dfv_engine::export::geometry::View { data: rgb, stride: w as usize * 3, w, h };
    let cancel = AtomicI32::new(0);
    dfv_engine::export::jpeg::write(&part, &view, 90, (1, 1), None, 0.0, 2, &cancel).map_err(|e| format!("{e:?}"))?;
    if let Err(e) = std::fs::rename(&part, &long) {
        let _ = std::fs::remove_file(&part);
        return Err(e.to_string());
    }
    prune(Some(cache));
    Ok(())
}

/// `_PREVIEW_NAME.fullmatch`: 40 lower-case hex digits, `.jpg`, maybe `.part`.
fn preview_name(name: &str) -> bool {
    let rest = name.strip_suffix(".part").unwrap_or(name);
    let Some(hexpart) = rest.strip_suffix(".jpg") else { return false };
    hexpart.len() == 40 && hexpart.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `prune_previews(keep)`: delete the least recently used previews past
/// `KEEP` files or `KEEP_BYTES`, and `.part` files older than 600 s; only
/// names this app gives its previews; `keep` is never deleted.
pub fn prune(keep: Option<&Path>) {
    let dir = dfv_engine::paths::long_path(&cache_dir());
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    let now = SystemTime::now();
    let mut found: Vec<(f64, u64, PathBuf)> = Vec::new();
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        if !preview_name(name) {
            continue;
        }
        let Ok(md) = e.metadata() else { continue };
        let mtime = md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map_or(0.0, |d| d.as_secs_f64());
        if name.ends_with(".part") {
            let age = now.duration_since(SystemTime::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64()) - mtime;
            if age > PART_AGE_S {
                let _ = std::fs::remove_file(e.path());
            }
        } else {
            found.push((mtime, md.len(), e.path()));
        }
    }
    // Newest first (Python sorts the tuples (mtime, size, path) reversed).
    found.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)).then(b.2.cmp(&a.2)));
    let keep_name = keep.and_then(|k| k.file_name()).map(|n| n.to_os_string());
    let mut total = 0u64;
    for (count, (_, size, path)) in found.iter().enumerate() {
        total += size;
        if (count >= KEEP || total > KEEP_BYTES) && path.file_name().map(|n| n.to_os_string()) != keep_name {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_this_app_gives() {
        let h = "0123456789abcdef0123456789abcdef01234567";
        assert!(preview_name(&format!("{h}.jpg")));
        assert!(preview_name(&format!("{h}.jpg.part")));
        assert!(!preview_name(&format!("{h}.JPG")));
        assert!(!preview_name(&format!("{}.jpg", h.to_uppercase())));
        assert!(!preview_name(&format!("{h}0.jpg")));
        assert!(!preview_name("window.ini"));
        assert!(!preview_name(&format!("{h}.part")));
    }

    #[test]
    fn shrunk_sizes() {
        assert_eq!(shrunk_size(256, 256), (256, 256));
        assert_eq!(shrunk_size(3000, 2000), (3000, 2000));
        assert_eq!(shrunk_size(6000, 4000), (3000, 2000));
        assert_eq!(shrunk_size(5184, 3456), (3000, 2000));
        assert_eq!(shrunk_size(4001, 3), (3000, 2));
    }

    #[test]
    fn shrink_copies_or_resizes() {
        let (w, h) = (5, 3);
        let src: Vec<u8> = (0..(w * 3 + 2) * h).map(|i| i as u8).collect();
        let (out, ow, oh) = shrink(&src, w as usize * 3 + 2, w, h).unwrap();
        assert_eq!((ow, oh), (5, 3));
        assert_eq!(&out[15..18], &src[17..20]);
        let big = vec![77u8; 6000 * 10 * 3];
        let (out, ow, oh) = shrink(&big, 6000 * 3, 6000, 10).unwrap();
        assert_eq!((ow, oh), (3000, 5));
        assert!(out.iter().all(|&v| v == 77));
    }

    #[test]
    fn no_preview_of_a_file_that_was_replaced() {
        let dir = std::env::temp_dir().join(format!("dfv-previews-replaced-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.ppm");
        let picture = |grey: u8| [&b"P6 2 2 255\n"[..], &[grey; 12]].concat();
        let at = |then: SystemTime| std::fs::File::options().write(true).open(&f).unwrap().set_modified(then).unwrap();
        let open = || Store::open(&f, Budget { ram: ram_for_an_open(), workers: 1 }).unwrap();
        let hour_ago = SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::write(&f, picture(1)).unwrap();
        at(hour_ago);
        let store = open();
        let kept = path_to_keep(&store).unwrap();
        assert_eq!(kept, cache_path(&f).unwrap());
        std::fs::write(&f, picture(2)).unwrap();
        assert!(cache_path(&f).unwrap() != kept && path_to_keep(&store).is_none());
        // On a stick: written just now, and maybe once more in the same two seconds.
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        at(UNIX_EPOCH + std::time::Duration::from_secs(now));
        assert!(path_to_keep(&open()).is_none());
        at(UNIX_EPOCH + std::time::Duration::from_secs(now - 60));
        assert!(path_to_keep(&open()).is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn key_has_python_fields() {
        let dir = std::env::temp_dir().join(format!("dfv-previews-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.bin");
        std::fs::write(&f, b"12345").unwrap();
        let key = cache_key(&f).unwrap();
        let parts: Vec<&str> = key.rsplitn(5, '|').collect();
        assert_eq!(parts[0], "2");
        assert_eq!(parts[1], "3000");
        assert_eq!(parts[3], "5");
        assert!(parts[2].parse::<i128>().unwrap() > 1_600_000_000_000_000_000);
        assert_eq!(parts[4], f.to_str().unwrap());
        assert!(cache_key(&dir.join("not there")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
