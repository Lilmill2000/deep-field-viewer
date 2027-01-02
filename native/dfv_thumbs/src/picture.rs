//! The small picture of a file that comes as a stream: read into memory (or, where it is large
//! or its reader wants a real file, copied to one of our own), then made on a thread of its own.
//! Windows gives the process that this runs in no limits, and asks for one picture after the
//! other: so here are limits for time, memory and size, and nothing that comes in can make it
//! wait for ever.

use std::fs::{self, File};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Once};
use std::time::{Duration, Instant, SystemTime};

use dfv_engine::lent::{lend, Lent};
use dfv_engine::{sniff, sys, Budget};
use dfv_jobs::options::{parse, Route};
use dfv_jobs::service::{self, Code, Fault, Grant, Pixels};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_TEMPORARY};
use windows::Win32::System::Com::{CoTaskMemFree, IStream, STATFLAG_DEFAULT, STATSTG};

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// For all of it, the reading of the stream too.
    pub time: Duration,
    /// Bytes: of memory, and of the file.
    pub memory: u64,
    pub file: u64,
    pub pixels: u64,
}

pub const LIMITS: Limits = Limits { time: Duration::from_secs(10), memory: 1 << 30, file: 2 << 30, pixels: 1_000_000_000 };

/// How long one that is told to stop may take for it.
const TO_STOP: Duration = Duration::from_millis(500);
/// The threads that may go on past that. With so many at it, no other is begun.
const LOST: usize = 2;
static AT_WORK: AtomicUsize = AtomicUsize::new(0);

/// The threads that one picture is given at the most: others want to work, too.
const THREADS: usize = 8;
/// What is looked at before all of a file is read.
const HEAD: usize = 64 << 10;
/// Files up to this size aren't copied: a new file costs 6 ms and more, as the virus scanner
/// looks at it, too.
const IN_MEMORY: u64 = 64 << 20;
/// What is read at once: between two of them the clock is looked at.
const PIECE: usize = 1 << 20;

fn fault(code: Code, message: &str) -> Fault {
    Fault::new(code, message)
}

fn late() -> Fault {
    fault(Code::Timeout, "it took too long")
}

/// What the stream says of its file.
pub struct About {
    /// In small letters, with its dot.
    pub ext: String,
    size: u64,
    /// Its contents lie in a cloud, and reading would fetch them.
    away: bool,
}

pub fn about(stream: &IStream) -> Result<About, Fault> {
    let mut stat = STATSTG::default();
    // SAFETY: a place for the answer; the name in it is ours to free.
    let name = unsafe {
        stream.Stat(&mut stat, STATFLAG_DEFAULT).map_err(|e| fault(Code::Unsupported, &format!("no Stat: {:08x}", e.code().0)))?;
        let name = if stat.pwcsName.is_null() { String::new() } else { String::from_utf16_lossy(stat.pwcsName.as_wide()) };
        CoTaskMemFree(Some(stat.pwcsName.0.cast()));
        name
    };
    // (shlwapi's streams of files have the attributes there: seen on Windows 11, written
    // nowhere. The Explorer's own have 0, but it asks no maker for a file that is offline.)
    let away = stat.reserved & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS).0 != 0;
    Ok(About { ext: sniff::extension(Path::new(&name)), size: stat.cbSize, away })
}

/// The picture, no side longer than `side`.
pub fn make(stream: &IStream, about: &About, side: u32, limits: &Limits) -> Result<Pixels, Fault> {
    let until = Instant::now() + limits.time;
    let plain = |e: &str| (2..=8).contains(&e.len()) && e.starts_with('.') && e[1..].bytes().all(|b| b.is_ascii_alphanumeric());
    if about.away {
        return Err(fault(Code::NotAvailable, "it is online only"));
    }
    if !plain(&about.ext) {
        return Err(fault(Code::Unsupported, "no ending"));
    }
    if about.size == 0 || about.size > limits.file {
        return Err(fault(Code::TooLarge, "empty, or too large"));
    }
    if AT_WORK.load(Ordering::Acquire) >= LOST {
        return Err(fault(Code::Busy, "earlier ones are still at work"));
    }
    let (ext, limits) = (about.ext.clone(), *limits);
    // (The TIFF reader wants a real file. So do some others, which say so below.)
    if about.size > IN_MEMORY.min(limits.memory / 8) || matches!(&*ext, ".tif" | ".tiff") {
        let copy = Copy::of(stream, about, until)?;
        return with_time(until, move |stop| from_file(&copy.0, &ext, side, &limits, stop));
    }
    let lent = in_memory(stream, about, until)?;
    let less = Limits { memory: limits.memory - about.size, ..limits };
    with_time(until, move |stop| match from_file(lent.path(), &ext, side, &less, stop) {
        // (Or so says a reader that only takes a real file.)
        Err(why) if asks_the_file(&why) && stop.load(Ordering::Acquire) == 0 => {
            let (copy, mut file) = Copy::new(&ext, lent.data().len() as u64)?;
            file.write_all(lent.data()).map_err(cannot)?;
            drop((file, lent));
            from_file(&copy.0, &ext, side, &limits, stop)
        }
        made => made,
    })
}

fn asks_the_file(why: &Fault) -> bool {
    // (`Crashed`: what Windows says of the name is nothing that is foreseen.)
    matches!(why.code, Code::Unsupported | Code::Damaged | Code::NotAvailable | Code::Crashed)
}

/// All of the stream's file, but of one that is no picture by its first bytes.
fn in_memory(stream: &IStream, about: &About, until: Instant) -> Result<Lent, Fault> {
    let mut data = Vec::new();
    // (One byte more: to see that it is longer than it says.)
    let whole = about.size as usize + 1;
    data.try_reserve_exact(whole).map_err(|_| fault(Code::NoMemory, "no memory"))?;
    data.resize(whole.min(HEAD), 0);
    let mut have = read(stream, &mut data, until)?;
    if !may_be(&data[..have], &about.ext) {
        return Err(fault(Code::Unsupported, "no picture"));
    }
    while have == data.len() && have < whole {
        data.resize(whole.min(have + PIECE), 0);
        have += read(stream, &mut data[have..], until)?;
    }
    if have == whole {
        return Err(fault(Code::Damaged, "longer than it says"));
    }
    data.truncate(have);
    Ok(lend(&about.ext, data))
}

/// `work` on a thread of its own, told to stop at `until` and then left behind.
fn with_time<T: Send + 'static>(until: Instant, work: impl FnOnce(&AtomicI32) -> Result<T, Fault> + Send + 'static) -> Result<T, Fault> {
    struct AtWork;
    impl Drop for AtWork {
        fn drop(&mut self) {
            AT_WORK.fetch_sub(1, Ordering::AcqRel);
        }
    }
    let (stop, (tell, told)) = (Arc::new(AtomicI32::new(0)), mpsc::channel());
    AT_WORK.fetch_add(1, Ordering::AcqRel);
    let (asked, there) = (stop.clone(), AtWork);
    // (As much as Windows gives a program's first thread: whoever reads nested things has use for it.)
    std::thread::Builder::new()
        .name("dfv thumbnail".into())
        .stack_size(8 << 20)
        .spawn(move || {
            let made = catch_unwind(AssertUnwindSafe(|| work(&asked)));
            // (Before it is told: the next one may come at once.)
            drop(there);
            let _ = tell.send(made.unwrap_or_else(|_| Err(fault(Code::Crashed, "a fault of the program's"))));
        })
        .map_err(|_| fault(Code::NoMemory, "no thread"))?;
    told.recv_timeout(until.saturating_duration_since(Instant::now())).or_else(|_| {
        stop.store(1, Ordering::Release);
        // (What it still makes counts: it is there.)
        told.recv_timeout(TO_STOP)
    }).unwrap_or_else(|_| Err(late()))
}

fn from_file(file: &Path, ext: &str, side: u32, limits: &Limits, stop: &AtomicI32) -> Result<Pixels, Fault> {
    let ask = parse(Route::Thumbnail, &format!("width={side}&height={side}&name=a{ext}"))?;
    let now = Budget::now();
    let budget = Budget { ram: now.ram.min(limits.memory), workers: now.workers.min(THREADS) };
    let most = service::Limits { pixels: limits.pixels, out_pixels: u64::from(side) * u64::from(side) };
    let looked = service::look(file, &ask, &most, budget)?;
    if stop.load(Ordering::Acquire) != 0 {
        return Err(late());
    }
    let pixels = service::pixels(looked, Grant { memory: budget.ram, threads: budget.workers, beside: false }, stop)?;
    let whole = pixels.width as usize * pixels.height as usize * 4;
    if whole == 0 || pixels.width.max(pixels.height) > side || pixels.rgba.len() != whole {
        return Err(fault(Code::Crashed, "a picture of another size"));
    }
    Ok(pixels)
}

// ----------------------------------------------------------------- the file of our own

/// A copy of the stream's file. It goes when this does.
struct Copy(PathBuf);

impl Drop for Copy {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn folder() -> PathBuf {
    std::env::temp_dir().join("Deep Field Viewer thumbnails")
}

/// What a host that was ended has left there. (Another may be at work now: not what is new.)
fn sweep(folder: &Path) {
    let old = |at: SystemTime| at.elapsed().is_ok_and(|t| t > Duration::from_secs(600));
    for file in fs::read_dir(folder).into_iter().flatten().flatten() {
        if file.metadata().and_then(|m| m.modified()).is_ok_and(old) {
            let _ = fs::remove_file(file.path());
        }
    }
}

fn cannot(e: std::io::Error) -> Fault {
    fault(Code::NoMemory, &format!("no file for it: {e}"))
}

impl Copy {
    /// An empty one, for so many bytes.
    fn new(ext: &str, size: u64) -> Result<(Copy, File), Fault> {
        static NUMBER: AtomicUsize = AtomicUsize::new(0);
        static SWEPT: Once = Once::new();
        let folder = folder();
        fs::create_dir_all(&folder).map_err(cannot)?;
        SWEPT.call_once(|| sweep(&folder));
        // (Left for others what a PC needs to go on.)
        if sys::disk_left(&folder).is_some_and(|left| left < size.saturating_add(512 << 20)) {
            return Err(fault(Code::NoMemory, "no room on the disk"));
        }
        let copy = Copy(folder.join(format!("{}-{}{ext}", std::process::id(), NUMBER.fetch_add(1, Ordering::Relaxed))));
        // (Temporary: Windows keeps it in memory while there is enough, and spares the disk.)
        let file = File::options().write(true).create(true).truncate(true).attributes(FILE_ATTRIBUTE_TEMPORARY.0).open(&copy.0).map_err(cannot)?;
        Ok((copy, file))
    }

    /// Read to its end, but for a file that is no picture by its first bytes.
    fn of(stream: &IStream, about: &About, until: Instant) -> Result<Copy, Fault> {
        let mut piece = Vec::new();
        piece.try_reserve_exact(PIECE).map_err(|_| fault(Code::NoMemory, "no memory"))?;
        piece.resize(PIECE, 0);
        let mut n = read(stream, &mut piece[..HEAD], until)?;
        if !may_be(&piece[..n], &about.ext) {
            return Err(fault(Code::Unsupported, "no picture"));
        }
        let (copy, mut file) = Copy::new(&about.ext, about.size)?;
        let mut all = 0;
        while n > 0 {
            all += n as u64;
            // (More than it said there is: not to be followed for ever.)
            if all > about.size {
                return Err(fault(Code::Damaged, "longer than it says"));
            }
            file.write_all(&piece[..n]).map_err(cannot)?;
            n = read(stream, &mut piece, until)?;
        }
        Ok(copy)
    }
}

/// As much of `into` as there is: 0 at the end.
fn read(stream: &IStream, into: &mut [u8], until: Instant) -> Result<usize, Fault> {
    let mut have = 0;
    while have < into.len() {
        if Instant::now() >= until {
            return Err(late());
        }
        let (rest, mut n) = (&mut into[have..], 0);
        // SAFETY: room for as many bytes as it is told.
        let result = unsafe { stream.Read(rest.as_mut_ptr().cast(), rest.len() as u32, Some(&mut n)) };
        if result.is_err() {
            return Err(fault(Code::Damaged, &format!("not to be read: {:08x}", result.0)));
        }
        if n == 0 {
            break;
        }
        have += (n as usize).min(into.len() - have);
    }
    Ok(have)
}

/// False for what other programs give the same endings: Windows' installer patches are
/// `.msp`, too, and may be hundreds of megabytes long.
fn may_be(head: &[u8], ext: &str) -> bool {
    const OTHERS: [&[u8]; 4] = [b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1", b"PK\x03\x04", b"MZ", b"7z\xBC\xAF\x27\x1C"];
    sniff::sniff(head, ext).is_some() || !OTHERS.iter().any(|other| head.starts_with(other))
}

#[cfg(test)]
pub mod tests;
