//! Files that are only in memory, for who has no file to name (the Explorer's thumbnails get
//! a stream: EXPLORER_THUMBNAILS.md). The engine opens what it reads by its path: here such
//! data get one, which no real file can have, and `mapped`, `first_look`, `sniff` and
//! `budget` look here first. A reader that opens its file in another way finds none there,
//! and says so: whoever lends puts the data into a real file then.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use crate::paths::long_path;

/// By the names that the engine opens.
static ALL: RwLock<Vec<(PathBuf, Arc<Vec<u8>>)>> = RwLock::new(Vec::new());
/// How many there are: nearly always none, and then nobody waits for the lock.
static THERE: AtomicUsize = AtomicUsize::new(0);

/// A folder that there can't be: "|" is in no name of Windows', and a device has no files in it.
const NOWHERE: &str = if cfg!(windows) { r"C:\|in memory|" } else { "/dev/null/in memory" };

/// To be opened by its path for as long as this is there. (What has been opened stays.)
pub struct Lent {
    path: PathBuf,
    data: Arc<Vec<u8>>,
}

/// `data`, a file with the ending `ext` (".jpg").
pub fn lend(ext: &str, data: Vec<u8>) -> Lent {
    static NUMBER: AtomicU64 = AtomicU64::new(0);
    let path = Path::new(NOWHERE).join(format!("{}{ext}", NUMBER.fetch_add(1, Ordering::Relaxed)));
    let lent = Lent { path: long_path(&path), data: Arc::new(data) };
    ALL.write().unwrap_or_else(PoisonError::into_inner).push((lent.path.clone(), lent.data.clone()));
    THERE.fetch_add(1, Ordering::Release);
    lent
}

impl Lent {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        ALL.write().unwrap_or_else(PoisonError::into_inner).retain(|(path, _)| *path != self.path);
        THERE.fetch_sub(1, Ordering::Release);
    }
}

/// What was lent as `file`.
pub(crate) fn of(file: &Path) -> Option<Arc<Vec<u8>>> {
    if THERE.load(Ordering::Acquire) == 0 {
        return None;
    }
    let all = ALL.read().unwrap_or_else(PoisonError::into_inner);
    all.iter().find(|(path, _)| path == file).map(|(_, data)| data.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::Budget;
    use crate::error::ErrorKind;
    use crate::mapped::Mapped;
    use crate::store::Store;

    #[test]
    fn as_long_as_it_is_lent() {
        let ppm = [&b"P6\n30 20\n255\n"[..], &[90; 1800]].concat();
        let (one, two) = (lend(".ppm", ppm.clone()), lend(".ppm", Vec::new()));
        assert!(one.path() != two.path() && one.data() == ppm && !one.path().exists());
        assert_eq!(long_path(one.path()), one.path());
        let budget = Budget { ram: 1 << 30, workers: 2 };
        let store = Store::open(one.path(), budget).unwrap();
        assert_eq!((store.header().width, store.header().height), (30, 20));
        // An empty one, one that is gone, and one that was opened before.
        assert_eq!(Store::open(two.path(), budget).err().unwrap().kind, ErrorKind::Damaged);
        let (path, data) = (one.path().to_path_buf(), Mapped::open(one.path(), 1 << 30, "PPM").unwrap());
        drop(one);
        assert!(Store::open(&path, budget).is_err() && Mapped::open_view(&path).is_none());
        assert_eq!(data.bytes(), ppm);
    }
}
