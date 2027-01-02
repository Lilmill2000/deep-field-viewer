//! A worker's folder: the picture as it came, and the one that is made of it
//! (ENGINE_DESIGN 4). The worker may put anything there, so all of it is opened and removed
//! by the folder's handle, and no link is followed.

use std::ffi::{CStr, CString};
use std::fs::{DirBuilder, File};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use dfv_engine::kinds::KINDS;
use libc::c_int;

/// What the worker makes.
pub const OUT: &CStr = c"out";

/// Held by a handle, and gone with this.
#[derive(Debug)]
pub struct JobDir {
    path: PathBuf,
    handle: File,
    /// The picture's name in it.
    put: OnceLock<String>,
}

impl JobDir {
    /// A new one in `work`, with a name that nobody can guess: another worker can still ask
    /// for the size of a file whose name it knows.
    pub fn new(work: &Path) -> io::Result<JobDir> {
        let mut name = [0u8; 16];
        // SAFETY: a buffer with its length.
        if unsafe { libc::getrandom(name.as_mut_ptr().cast(), name.len(), 0) } != name.len() as isize {
            return Err(io::Error::last_os_error());
        }
        let path = work.join(format!("job-{:032x}", u128::from_ne_bytes(name)));
        DirBuilder::new().mode(0o700).create(&path)?;
        let handle = open_in(None, &c_path(&path)?, libc::O_RDONLY | libc::O_DIRECTORY)?;
        Ok(JobDir { path, handle, put: OnceLock::new() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The picture `spooled`, which is in the same file system, as `in.<ext>`. (A link: the
    /// other name stays for a second try in another worker, and is the caller's to remove.)
    /// An `ext` that the engine doesn't know is left out.
    pub fn put(&self, spooled: &Path, ext: Option<&str>) -> io::Result<()> {
        let ext = ext.filter(|ext| known(ext));
        let name = ext.map_or("in".into(), |ext| format!("in.{ext}"));
        let (from, to) = (c_path(spooled)?, CString::new(&*name)?);
        // SAFETY: two names with their NULs, and an open folder.
        if unsafe { libc::linkat(libc::AT_FDCWD, from.as_ptr(), self.handle.as_raw_fd(), to.as_ptr(), 0) } != 0 {
            let e = io::Error::last_os_error();
            // (File systems without links.)
            if !matches!(e.raw_os_error(), Some(libc::EPERM | libc::EOPNOTSUPP | libc::ENOSYS | libc::EMLINK)) {
                return Err(e);
            }
            let mut copy = open_in(Some(self.handle.as_fd()), &to, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?;
            io::copy(&mut File::open(spooled)?, &mut copy)?;
        }
        self.put.set(name).map_err(|_| io::ErrorKind::AlreadyExists.into())
    }

    /// A handle of its own.
    pub fn handle(&self) -> io::Result<File> {
        self.handle.try_clone()
    }

    /// The name that `put` gave it.
    pub fn picture(&self) -> Option<&str> {
        self.put.get().map(|name| &**name)
    }

    /// What the worker made: a plain file with no other name, of `most` bytes at the most.
    /// (To be asked for when the worker is gone, and can't change it any more.)
    pub fn made(&self, most: u64) -> io::Result<File> {
        // (A FIFO would hold up the open itself.)
        let file = open_in(Some(self.handle.as_fd()), OUT, libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY)?;
        let is = file.metadata()?;
        if !is.is_file() || is.nlink() != 1 || is.len() > most {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "not a file of its own"));
        }
        Ok(file)
    }
}

impl Drop for JobDir {
    fn drop(&mut self) {
        let _ = empty(self.handle.as_fd());
        let _ = std::fs::remove_dir(&self.path); // (Follows no link, either.)
    }
}

/// The folder `work` for this server alone: made if it isn't there, and emptied of what an
/// earlier one left. It is this one's as long as the file is open.
pub fn take(work: &Path) -> io::Result<File> {
    DirBuilder::new().mode(0o700).recursive(true).create(work)?;
    // (It may be a link: systemd makes `StateDirectory` one under `DynamicUser`.)
    let handle = File::open(work)?;
    let is = handle.metadata()?;
    // SAFETY: only asks.
    if is.uid() != unsafe { libc::geteuid() } || is.mode() & 0o022 != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "others can write to it"));
    }
    // SAFETY: an open file.
    if unsafe { libc::flock(handle.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error());
    }
    empty(handle.as_fd())?;
    Ok(handle)
}

/// Remove all that is in `folder`, and nothing that a link there leads to.
pub fn empty(folder: BorrowedFd) -> io::Result<()> {
    // (Some names at a time, as there may be any number of them, and collected first: what a
    // folder lists while it changes isn't told.)
    loop {
        let (mut answer, mut any) = (Ok(()), false);
        let some = names(folder, 1000)?;
        for name in &some {
            // SAFETY: an open folder and a name with its NUL.
            let gone = |how| unsafe { libc::unlinkat(folder.as_raw_fd(), name.as_ptr(), how) } == 0;
            if !gone(0) {
                let inner = open_in(Some(folder), name, libc::O_RDONLY | libc::O_DIRECTORY);
                if let Err(e) = inner.and_then(|inner| empty(inner.as_fd())) {
                    answer = Err(e);
                    continue;
                }
                if !gone(libc::AT_REMOVEDIR) {
                    answer = Err(io::Error::last_os_error());
                    continue;
                }
            }
            any = true;
        }
        if some.is_empty() || !any {
            return answer;
        }
    }
}

/// How many names there are in `folder`; `most`, if there are more.
pub fn count(folder: BorrowedFd, most: usize) -> io::Result<usize> {
    names(folder, most).map(|all| all.len())
}

/// Bytes of the disk that the files in `folder` take, of the first `most`.
pub fn bytes(folder: BorrowedFd, most: usize) -> io::Result<u64> {
    let size = |name: CString| {
        // SAFETY: an open folder, a name with its NUL, and a structure to write to.
        unsafe {
            let mut is: libc::stat = std::mem::zeroed();
            let found = libc::fstatat(folder.as_raw_fd(), name.as_ptr(), &mut is, libc::AT_SYMLINK_NOFOLLOW) == 0;
            if found { is.st_blocks as u64 * 512 } else { 0 }
        }
    };
    Ok(names(folder, most)?.into_iter().map(size).sum())
}

/// What is in `folder`, `most` of it.
fn names(folder: BorrowedFd, most: usize) -> io::Result<Vec<CString>> {
    // (A handle of its own: `closedir` closes it.)
    let own = open_in(Some(folder), c".", libc::O_RDONLY | libc::O_DIRECTORY)?;
    let mut all = Vec::new();
    // SAFETY: a folder's handle, which belongs to `dir` from `fdopendir` on; what
    // `readdir` gives is read before it is asked again.
    unsafe {
        let dir = libc::fdopendir(std::os::fd::IntoRawFd::into_raw_fd(own));
        if dir.is_null() {
            return Err(io::Error::last_os_error());
        }
        while all.len() < most {
            let one = libc::readdir(dir);
            if one.is_null() {
                break;
            }
            let name = CStr::from_ptr((*one).d_name.as_ptr());
            if name != c"." && name != c".." {
                all.push(name.to_owned());
            }
        }
        libc::closedir(dir);
    }
    Ok(all)
}

/// `name` in `folder`, without following a link that it may be.
fn open_in(folder: Option<BorrowedFd>, name: &CStr, how: c_int) -> io::Result<File> {
    let folder = folder.map_or(libc::AT_FDCWD, |f| f.as_raw_fd());
    // SAFETY: a name with its NUL; the new handle is ours.
    unsafe {
        let fd = libc::openat(folder, name.as_ptr(), how | libc::O_NOFOLLOW | libc::O_CLOEXEC, 0o600);
        if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(File::from_raw_fd(fd)) }
    }
}

fn c_path(path: &Path) -> io::Result<CString> {
    Ok(CString::new(path.as_os_str().as_bytes())?)
}

/// Whether the engine has a kind with this extension.
fn known(ext: &str) -> bool {
    KINDS.iter().flat_map(|kind| kind.exts).any(|known| known.strip_prefix('.') == Some(ext))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn place(name: &str) -> PathBuf {
        let place = std::env::temp_dir().join(format!("dfv-jobdir-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&place);
        drop(take(&place).unwrap());
        place
    }

    #[test]
    fn the_picture_stays_for_a_second_try() {
        let work = place("put");
        let spooled = work.join("7");
        fs::write(&spooled, "picture").unwrap();
        for (ext, name) in [(Some("jpg"), "in.jpg"), (Some("../x"), "in"), (Some("JPG"), "in"), (Some(""), "in"), (None, "in")] {
            let job = JobDir::new(&work).unwrap();
            assert_eq!(fs::metadata(job.path()).unwrap().permissions().mode() & 0o777, 0o700);
            job.put(&spooled, ext).unwrap();
            assert_eq!(job.picture(), Some(name));
            assert_eq!(fs::read(job.path().join(name)).unwrap(), b"picture");
            assert!(job.put(&spooled, ext).is_err());
            let path = job.path().to_owned();
            drop(job);
            assert!(!path.exists());
        }
        assert_eq!(fs::read_dir(&work).unwrap().count(), 1);
        fs::remove_dir_all(&work).unwrap();
    }

    /// Whatever a worker leaves as `out`: a plain file of its own is taken, all else refused,
    /// at once, and what a link leads to is left alone.
    #[test]
    fn only_a_plain_file_is_taken() {
        let work = place("out");
        let secret = work.join("secret");
        fs::create_dir(work.join("others")).unwrap();
        fs::write(&secret, "secret").unwrap();
        fs::write(work.join("others/one"), "one").unwrap();
        let fifo = |path: &Path| {
            // SAFETY: a name with its NUL.
            assert_eq!(unsafe { libc::mkfifo(c_path(path).unwrap().as_ptr(), 0o600) }, 0);
        };
        type Make<'a> = (&'a str, Box<dyn Fn(&Path) + 'a>, bool);
        let all: [Make; 9] = [
            ("nothing", Box::new(|_| ()), false),
            ("plain", Box::new(|out| fs::write(out, "12345").unwrap()), true),
            ("empty", Box::new(|out| fs::write(out, "").unwrap()), true),
            ("too long", Box::new(|out| fs::write(out, "123456").unwrap()), false),
            ("link", Box::new(|out| symlink(&secret, out).unwrap()), false),
            ("second name", Box::new(|out| fs::hard_link(&secret, out).unwrap()), false),
            ("fifo", Box::new(|out| fifo(out)), false),
            ("folder", Box::new(|out| fs::create_dir_all(out.join("a/b")).unwrap()), false),
            ("device", Box::new(|out| symlink("/dev/zero", out).unwrap()), false),
        ];
        for (name, make, good) in all {
            let job = JobDir::new(&work).unwrap();
            make(&job.path().join("out"));
            symlink(work.join("others"), job.path().join("way")).unwrap();
            fs::write(job.path().join("more"), "").unwrap();
            let t = std::time::Instant::now();
            assert_eq!(job.made(5).is_ok(), good, "{name}");
            assert!(t.elapsed().as_millis() < 500, "{name}");
            let path = job.path().to_owned();
            drop(job);
            assert!(!path.exists(), "{name}");
        }
        assert_eq!((fs::read(&secret).unwrap(), fs::read(work.join("others/one")).unwrap()), (b"secret".into(), b"one".into()));
        fs::remove_dir_all(&work).unwrap();
    }

    #[test]
    fn any_number_of_files() {
        let work = place("many");
        let job = JobDir::new(&work).unwrap();
        for n in 0..2500 {
            fs::write(job.path().join(n.to_string()), [1; 5000]).unwrap();
        }
        let folder = job.handle().unwrap();
        assert_eq!((count(folder.as_fd(), 1001).unwrap(), count(folder.as_fd(), 5000).unwrap()), (1001, 2500));
        assert!((10 * 5000..100 * 5000).contains(&bytes(folder.as_fd(), 10).unwrap()));
        let path = job.path().to_owned();
        drop(job);
        assert!(!path.exists());
        fs::remove_dir_all(&work).unwrap();
    }

    #[test]
    fn a_folder_for_one_server() {
        let work = place("take");
        fs::create_dir_all(work.join("job-1/deep")).unwrap();
        fs::write(work.join("job-1/deep/in.jpg"), "left").unwrap();
        symlink("/etc", work.join("job-1/etc")).unwrap();
        let held = take(&work).unwrap();
        assert_eq!(fs::read_dir(&work).unwrap().count(), 0);
        assert!(take(&work).is_err(), "two at once");
        drop(held);
        fs::set_permissions(&work, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(take(&work).is_err(), "others can write to it");
        fs::remove_dir_all(&work).unwrap();
        // A link is followed, and what it leads to is somebody else's.
        symlink("/tmp", &work).unwrap();
        assert!(take(&work).is_err());
        fs::remove_file(&work).unwrap();
    }
}
