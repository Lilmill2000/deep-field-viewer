//! Where a call's files are: a folder of its own for what is made, and for a picture that
//! came as bytes. On Linux those are in memory, as a file without a name.

use std::hash::{BuildHasher, RandomState};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Once;
use std::time::Duration;

/// A new folder that only this user may read, gone when dropped.
pub struct Folder(PathBuf);

/// How the name of each begins. After that come the process, a number and a random one: in a
/// container the process often has the same number after every start.
const NAME: &str = "deepfield-";

/// What a call left whose process ended meanwhile is deleted once it is so old. (Others are at
/// work now.)
const OLD: Duration = Duration::from_secs(24 * 60 * 60);

fn a_name(name: &str) -> bool {
    let parts: Vec<&str> = name.strip_prefix(NAME).unwrap_or_default().split('-').collect();
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    matches!(parts[..], [process, n, random] if digits(process) && digits(n) && random.len() == 16 && random.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Delete such folders of this user in `temp` that are older than `old`.
fn sweep(temp: &Path, old: Duration) {
    for file in std::fs::read_dir(temp).into_iter().flatten().flatten().filter(|f| f.file_name().to_str().is_some_and(a_name)) {
        // (Of the entry itself: no link is followed.)
        let Ok(about) = file.metadata() else { continue };
        #[cfg(unix)]
        // SAFETY: only asks.
        let mine = std::os::unix::fs::MetadataExt::uid(&about) == unsafe { libc::geteuid() };
        #[cfg(not(unix))]
        let mine = true;
        if mine && about.is_dir() && about.modified().is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= old)) {
            let _ = std::fs::remove_dir_all(file.path());
        }
    }
}

impl Folder {
    pub fn new() -> io::Result<Folder> {
        static N: AtomicU32 = AtomicU32::new(0);
        static SWEPT: Once = Once::new();
        let (temp, process) = (std::env::temp_dir(), std::process::id());
        SWEPT.call_once(|| sweep(&temp, OLD));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut how = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut how, 0o700);
        // (One that is there already is another's and is never used.)
        for _ in 0..1000 {
            let n = N.fetch_add(1, Ordering::Relaxed);
            let path = temp.join(format!("{NAME}{process}-{n}-{:016x}", RandomState::new().hash_one(n)));
            match how.create(&path) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                made => return made.map(|()| Folder(path)),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A picture to read, by its path. What holds its bytes goes when this does.
pub struct Source {
    pub path: PathBuf,
    #[cfg(target_os = "linux")]
    _memory: Option<std::fs::File>,
    _folder: Option<Folder>,
}

impl Source {
    pub fn file(path: PathBuf) -> Source {
        Source {
            path,
            #[cfg(target_os = "linux")]
            _memory: None,
            _folder: None,
        }
    }

    /// The bytes of a picture, under a name that ends in `ext`.
    pub fn bytes(data: &[u8], ext: Option<&str>) -> io::Result<Source> {
        // (Some kinds are told by it. Nothing else of a name gets here.)
        let ext = ext.filter(|ext| !ext.is_empty() && ext.bytes().all(|b| b.is_ascii_alphanumeric()));
        let name = ext.map_or("picture".into(), |ext| format!("picture.{ext}"));
        #[cfg(target_os = "linux")]
        if let Some(source) = in_memory(data, &name) {
            return Ok(source);
        }
        let folder = Folder::new()?;
        let path = folder.path().join(name);
        std::fs::write(&path, data)?;
        Ok(Source { _folder: Some(folder), ..Source::file(path) })
    }
}

/// None where the system can't, or has no room.
#[cfg(target_os = "linux")]
fn in_memory(data: &[u8], name: &str) -> Option<Source> {
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd};
    // SAFETY: a name that ends with a zero; the number is a new file of ours.
    let mut memory = unsafe {
        let fd = libc::memfd_create(c"deepfield".as_ptr(), libc::MFD_CLOEXEC);
        (fd >= 0).then(|| std::fs::File::from_raw_fd(fd))?
    };
    memory.write_all(data).ok()?;
    let held = PathBuf::from(format!("/proc/self/fd/{}", memory.as_raw_fd()));
    if !held.exists() {
        return None; // (There is no /proc.)
    }
    let folder = Folder::new().ok()?;
    let path = folder.path().join(name);
    std::os::unix::fs::symlink(held, &path).ok()?;
    Some(Source { path, _memory: Some(memory), _folder: Some(folder) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_are_a_file_for_as_long_as_they_are_held() {
        for (ext, ends) in [(None, "picture"), (Some("tga"), "picture.tga"), (Some("../x"), "picture"), (Some(""), "picture")] {
            let source = Source::bytes(b"some bytes", ext).unwrap();
            assert!(source.path.ends_with(ends), "{ext:?}: {:?}", source.path);
            assert_eq!(std::fs::read(&source.path).unwrap(), b"some bytes");
            let (path, folder) = (source.path.clone(), source.path.parent().unwrap().to_owned());
            drop(source);
            assert!(!path.exists() && !folder.exists(), "{ext:?}");
        }
    }

    #[test]
    fn what_a_process_left_goes_when_it_is_old() {
        let folder = Folder::new().unwrap();
        let temp = folder.path();
        assert!(a_name(temp.file_name().unwrap().to_str().unwrap()));
        let (left, others) = ("deepfield-12-3-00ff00ff00ff00ff", ["deepfield-check-abc", "deepfield-1-2", "deepfield-1-2-00ff00ff00ff00f", "deepfield--2-00ff00ff00ff00ff", "x"]);
        for name in others.into_iter().chain([left]) {
            std::fs::create_dir(temp.join(name)).unwrap();
            std::fs::write(temp.join(name).join("picture"), "bytes").unwrap();
        }
        // (A file of such a name isn't ours.)
        std::fs::write(temp.join("deepfield-1-2-00ff00ff00ff00ff"), "").unwrap();
        sweep(temp, OLD);
        assert!(temp.join(left).exists());
        sweep(temp, Duration::ZERO);
        assert!(!temp.join(left).exists() && temp.join("deepfield-1-2-00ff00ff00ff00ff").exists());
        assert!(others.iter().all(|name| temp.join(name).join("picture").exists()));
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_is_for_this_user_only() {
        use std::os::unix::fs::PermissionsExt;
        let folder = Folder::new().unwrap();
        assert_eq!(folder.path().metadata().unwrap().permissions().mode() & 0o777, 0o700);
    }
}
