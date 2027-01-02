//! Memory promised to work that can't be told "no" on the way (P6-F10): a
//! camera RAW is developed inside a crate whose failed allocation ends the
//! program. So the whole need is asked for before the work starts, and since
//! the work then takes it bit by bit, it stays promised until the work ends:
//! a second development, or a frame, that wouldn't fit beside it waits.

use std::io::{self, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use crate::budget::available_ram;
use crate::error::Error;
use crate::messages;
use crate::sys::kept::{self, Kept};
use crate::sys::spare::Unasked;

/// Bytes promised to the work running now.
static PROMISED: Mutex<u128> = Mutex::new(0);
/// What of them is held already (`sys::kept`): the system has less left by that. Changed while
/// `PROMISED` is locked.
static HELD: AtomicU64 = AtomicU64::new(0);
/// Told when some of it ends.
static ENDED: Condvar = Condvar::new();

/// How often who waits looks again.
const LOOK: Duration = Duration::from_millis(4);

fn promised() -> MutexGuard<'static, u128> {
    PROMISED.lock().unwrap_or_else(|p| p.into_inner())
}

/// Of `promised` bytes what the system is still to be asked for.
fn to_come(promised: u128) -> u128 {
    promised.saturating_sub(HELD.load(Ordering::Acquire) as u128)
}

/// Holds `need` bytes, if that is wanted. None when they aren't to be had. (`PROMISED` is locked.)
fn hold(wanted: bool, need: u128) -> Option<Option<Kept>> {
    if !wanted {
        return Some(None);
    }
    let kept = kept::keep(usize::try_from(need).ok()?)?;
    // (Linux and macOS hold nothing.)
    HELD.fetch_add(if cfg!(windows) { need as u64 } else { 0 }, Ordering::AcqRel);
    Some(Some(kept))
}

/// Whether this process can get `bytes` more now, found by getting them.
/// (Windows counts memory as taken when it is asked for, used or not. `black_box`: an
/// optimizer may leave out asking for memory that nobody looks at, and say it was got.)
fn to_be_had(bytes: u128) -> bool {
    let mut probe: Vec<u8> = Vec::new();
    usize::try_from(bytes).is_ok_and(|n| std::hint::black_box(&mut probe).try_reserve_exact(n).is_ok())
}

/// The same while other work runs. Only asked: what a try gets is missing for
/// a moment, and the work may want it in that moment.
fn said_to_be_had(bytes: u128) -> bool {
    // (Under `ulimit -v` the addresses run out before the memory.)
    u64::try_from(bytes).is_ok_and(crate::sys::could_have)
}

/// What the work's many small blocks take beside what they hold, where addresses are
/// counted (`ulimit -v`): Linux' heap grows by pieces and leaves gaps. (A RAW whose need
/// just fitted ended the program at some limits: P6-W5c.)
fn gaps() -> u128 {
    #[cfg(target_os = "linux")]
    if crate::sys::addresses().is_some() {
        return 8 << 20;
    }
    0
}

/// A task of the pool doesn't wait for other work: that may need its thread.
pub(crate) fn may_wait() -> bool {
    dfv_core::api::pool().current_thread_index().is_none()
}

/// Memory promised, until this is dropped. Whoever holds one takes no second
/// and no `Frame`: either may wait for the first to end.
pub(crate) struct Room(u128, #[allow(dead_code)] Option<Unasked>, Option<Kept>);

impl Room {
    /// `need` bytes: free, to be had, and not promised to others. While they
    /// are, this waits for the others to end (what they have taken by now is
    /// counted twice: seldom a longer wait, never a promise too many). A
    /// Memory error when there is no room though nothing else runs. It is held for the
    /// work from now on (Windows), whoever wants memory meanwhile: only for work that takes
    /// its own from our allocator, as what a library asks the system for comes on top.
    pub(crate) fn take(need: u128, cancel: &AtomicI32) -> Result<Room, Error> {
        Room::when(to_be_had, true, need, cancel)
    }

    /// `alone`: how to find out while nothing else is promised. `keep`: it is held.
    #[inline(never)]
    fn when(alone: fn(u128) -> bool, keep: bool, need: u128, cancel: &AtomicI32) -> Result<Room, Error> {
        let mut held = promised();
        loop {
            let all = need + *held;
            let had = if *held == 0 { alone } else { said_to_be_had };
            if all as f64 <= available_ram() as f64 * 0.95 && had(to_come(all) + gaps()) {
                if let Some(kept) = hold(keep, need) {
                    *held = all;
                    return Ok(Room(need, Some(Unasked::begin()), kept));
                }
            }
            if *held == 0 || !may_wait() {
                return Err(Error::memory(messages::NO_MEMORY_TO_READ));
            }
            held = ENDED.wait_timeout(held, LOOK).unwrap_or_else(|p| p.into_inner()).0;
            if cancel.load(Ordering::Relaxed) != 0 {
                return Err(Error::cancelled());
            }
        }
    }
}

/// Room for some of the system's decoders of `each` bytes, for `beside` and
/// 16 MB: how many there is room for now, one to `most`. (Windows' HEVC decoder
/// waits for ever for a thread of its own that was refused memory: P6-W5.)
pub(crate) fn for_decoders(most: usize, each: u128, beside: u128, cancel: &AtomicI32) -> Result<(usize, Room), Error> {
    let beside = beside + (16 << 20);
    let fit = |left: Option<u64>| {
        let left = left.map_or(u64::MAX, |left| left.min(available_ram())) as u128;
        let n = (left * 9 / 10).saturating_sub(beside + gaps()) / each.max(1);
        n.clamp(1, most.max(1) as u128) as usize
    };
    let mut n = fit(crate::sys::left());
    // (The picture's own frame is there by now and not written to yet, which Linux doesn't
    // count: with 200 MB left and one of 60, four decoders of 40 MB were refused where two
    // fit. Looked at only then: it means a look at every large block's pages. P6-L8.)
    if n > 1 && !said_to_be_had(beside + n as u128 * each + gaps()) {
        n = fit(crate::sys::could_fill()).min(n);
    }
    // (Not by getting it: that is 100 MB which the program never has at once.)
    Ok((n, Room::when(said_to_be_had, false, beside + n as u128 * each, cancel)?))
}

impl Room {
    /// `need` bytes at once or not at all: for work whose threads hold several
    /// (they can't wait for each other), and take what they were promised
    /// while others ask. So it is only asked for.
    #[inline(never)]
    pub(crate) fn now(need: u64) -> Option<Room> {
        Some(Room(Room::asking(need)?.keep(), Some(Unasked::begin()), None))
    }

    /// The same, held from now on as `take`'s is.
    pub(crate) fn now_held(need: u64) -> Option<Room> {
        let mut held = promised();
        let all = need as u128 + *held;
        let kept = said_to_be_had(to_come(all)).then(|| hold(true, need as u128)).flatten()?;
        *held = all;
        Some(Room(need as u128, Some(Unasked::begin()), kept))
    }

    /// The same for work that asks for its large blocks and can be refused one.
    #[inline(never)]
    pub(crate) fn asking(need: u64) -> Option<Room> {
        let mut held = promised();
        let all = need as u128 + *held;
        said_to_be_had(to_come(all)).then(|| {
            *held = all;
            Room(need as u128, None, None)
        })
    }

    /// What was promised, which stays so.
    fn keep(self) -> u128 {
        let need = self.0;
        std::mem::forget(self);
        need
    }
}

impl Drop for Room {
    #[inline(never)]
    fn drop(&mut self) {
        let mut held = promised();
        *held -= self.0;
        if let Some(kept) = self.2.take() {
            HELD.fetch_sub(if cfg!(windows) { self.0 as u64 } else { 0 }, Ordering::AcqRel);
            drop(kept);
        }
        drop(held);
        ENDED.notify_all();
    }
}

/// Before a frame of `len` bytes is taken: waits while there isn't room for
/// it beside what is promised. Whether there is room for the frame itself is
/// for its own allocation to find out, made while the answer is held.
pub(crate) fn beside(len: usize) -> MutexGuard<'static, u128> {
    let mut held = promised();
    while *held > 0 && !said_to_be_had(to_come(*held) + len as u128) && may_wait() {
        // (Memory comes back by others than those who promised, too, and nobody tells of that.)
        held = ENDED.wait_timeout(held, LOOK).unwrap_or_else(|p| p.into_inner()).0;
    }
    held
}

// -- Large blocks ask first (P6-W5) --------------------------------------------------
//
// A refused `vec![0; n]` or `collect` ends the program, unless it is small enough
// for what is held back (`sys::spare::LARGEST`). Whatever grows with the picture
// or its file is asked for with one of these.

fn no_room<E>(_: E) -> Error {
    Error::memory(messages::NO_MEMORY_TO_READ)
}

/// Room for `n` more, as `Vec::reserve` makes it.
pub(crate) fn more<T>(v: &mut Vec<T>, n: usize) -> Result<(), Error> {
    v.try_reserve(n).map_err(no_room)
}

/// `n` zeros. The system's own, as `vec![0; n]` has them: written one by one they
/// would take a GIF's palette half its time.
pub fn filled<T: Plain>(n: usize) -> Result<Vec<T>, Error> {
    let layout = std::alloc::Layout::array::<T>(n).map_err(no_room)?;
    if layout.size() == 0 {
        return Ok(Vec::new());
    }
    // SAFETY: the size is not 0; the memory is the global allocator's, `n` values
    // whose bits may all be 0 (`Plain`), and the vector's own.
    unsafe {
        let p = std::alloc::alloc_zeroed(layout) as *mut T;
        if p.is_null() { Err(no_room(())) } else { Ok(Vec::from_raw_parts(p, n, n)) }
    }
}

/// # Safety
/// All bits 0 must be a value of the type.
pub unsafe trait Plain: Copy + Default + Send + Sync + 'static {}
// SAFETY: 0.
unsafe impl Plain for u8 {}
// SAFETY: 0.
unsafe impl Plain for i8 {}
// SAFETY: 0.
unsafe impl Plain for u16 {}
// SAFETY: 0.
unsafe impl Plain for i16 {}
// SAFETY: 0.
unsafe impl Plain for i32 {}
// SAFETY: 0.
unsafe impl Plain for u32 {}
// SAFETY: 0.
unsafe impl Plain for u64 {}
// SAFETY: 0.0.
unsafe impl Plain for f32 {}
// SAFETY: 0.0.
unsafe impl Plain for f64 {}
// SAFETY: 0, four times (the nodes of a CMYK profile's table).
unsafe impl Plain for [u16; 4] {}
// SAFETY: 0, four times (the cells of a GIF's palette).
unsafe impl Plain for [u32; 4] {}
// SAFETY: 0, four times.
unsafe impl Plain for [u64; 4] {}
// SAFETY: 0, four times.
unsafe impl Plain for [u8; 4] {}
// SAFETY: 0.0, four times.
unsafe impl Plain for [f32; 4] {}

/// `from` once more.
pub(crate) fn copied<T: Clone>(from: &[T]) -> Result<Vec<T>, Error> {
    let mut v = Vec::new();
    v.try_reserve_exact(from.len()).map_err(no_room)?;
    v.extend_from_slice(from);
    Ok(v)
}

/// The `parts` of `file` (from, to), one after the other.
pub(crate) fn joined(file: &[u8], parts: &[(usize, usize)]) -> Result<Vec<u8>, Error> {
    let mut v = Vec::new();
    more(&mut v, parts.iter().map(|p| p.1 - p.0).sum())?;
    parts.iter().for_each(|p| v.extend_from_slice(&file[p.0..p.1]));
    Ok(v)
}

/// How many pieces were left out that there was no room for (`or_left_out`).
static LEFT_OUT: AtomicUsize = AtomicUsize::new(0);

/// `piece`, for a reader that can only go on without one it had no room for: what
/// comes of it isn't used (`work::unless_no_memory` around it says why).
pub(crate) fn or_left_out<T>(piece: Result<T, Error>) -> Option<T> {
    if piece.is_err() {
        leave_out();
    }
    piece.ok()
}

/// Whether there is room for `n` more, for work that can't give an error back; where
/// there is none it leaves its part out, as with `or_left_out`.
pub(crate) fn had<T>(v: &mut Vec<T>, n: usize) -> bool {
    or_left_out(more(v, n)).is_some()
}

/// Something was not done for want of memory, whatever is made of that: a C
/// library's refused request, which `sys::spare` doesn't hear of, comes here.
pub(crate) fn leave_out() {
    LEFT_OUT.fetch_add(1, Ordering::AcqRel);
}

pub(crate) fn left_out() -> usize {
    LEFT_OUT.load(Ordering::Acquire)
}

/// A colour profile once more: some have megabytes.
pub(crate) fn profile(icc: &[u8]) -> Vec<u8> {
    or_left_out(copied(icc)).unwrap_or_default()
}

/// What `items` gives, at most `n` of them.
pub(crate) fn collected<T>(n: usize, items: impl Iterator<Item = T>) -> Result<Vec<T>, Error> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).map_err(no_room)?;
    v.extend(items.take(n));
    Ok(v)
}

/// Places for `n` tiles that come later. (Each is up to 400 bytes, and there may be
/// 65,536: more than what is held back answers.)
pub(crate) fn places<T>(n: usize) -> Result<Vec<OnceLock<T>>, Error> {
    collected(n, std::iter::repeat_with(OnceLock::new))
}

/// A file in memory: what is written asks first for its room, as `more` does (a
/// `Vec` or a `Cursor` that is written to doesn't).
#[derive(Default)]
pub(crate) struct Written {
    pub bytes: Vec<u8>,
    at: usize,
}

impl Write for Written {
    fn write(&mut self, from: &[u8]) -> io::Result<usize> {
        let end = self.at + from.len();
        let no_room = |_| io::Error::from(io::ErrorKind::OutOfMemory);
        self.bytes.try_reserve(end.saturating_sub(self.bytes.len())).map_err(no_room)?;
        if self.at > self.bytes.len() {
            self.bytes.resize(self.at, 0);
        }
        let over = from.len().min(self.bytes.len() - self.at);
        self.bytes[self.at..self.at + over].copy_from_slice(&from[..over]);
        self.bytes.extend_from_slice(&from[over..]);
        self.at = end;
        Ok(from.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Written {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::Current(by) => (self.at as u64).checked_add_signed(by),
            SeekFrom::End(by) => (self.bytes.len() as u64).checked_add_signed(by),
        };
        self.at = at.and_then(|at| usize::try_from(at).ok()).ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at as u64)
    }
}

/// What takes the system long to take back.
const LONG: usize = 16 << 20;

/// Give back `what`, of `bytes` bytes, where somebody waits for the end of a work that was
/// cancelled: on a thread of its own, if it takes long. The system takes 100 MB back in
/// 10 ms, and in 50 where all its CPUs have other work.
pub(crate) fn given_back<T: Send + 'static>(what: T, bytes: usize) {
    if bytes >= LONG && dfv_core::api::room_for_a_helper().is_ok() {
        // (No thread to be had: it goes here, with the closure.)
        let _ = std::thread::Builder::new().name("dfv-free".into()).spawn(move || drop(what));
    }
}

/// `io::BufWriter`, whose buffer may be refused in words: that one's is a plain request,
/// and one of 1 MB ends the program when what is held back (`sys::spare`) is used up
/// (P6-L10). What is still in it is written by `flush` or `done`, not by a drop.
pub(crate) struct Buffered<W: Write> {
    held: Vec<u8>,
    out: W,
}

impl<W: Write> Buffered<W> {
    pub fn new(size: usize, out: W) -> io::Result<Buffered<W>> {
        let mut held = Vec::new();
        held.try_reserve_exact(size).map_err(|_| io::ErrorKind::OutOfMemory)?;
        Ok(Buffered { held, out })
    }

    fn send(&mut self) -> io::Result<()> {
        let sent = self.out.write_all(&self.held);
        self.held.clear();
        sent
    }

    /// All of it written: what it was written to.
    pub fn done(mut self) -> io::Result<W> {
        self.send()?;
        Ok(self.out)
    }

    /// The same without what is still held.
    pub fn given_up(self) -> W {
        self.out
    }
}

impl<W: Write> Write for Buffered<W> {
    #[inline]
    fn write(&mut self, from: &[u8]) -> io::Result<usize> {
        self.write_all(from).map(|()| from.len())
    }

    #[inline]
    fn write_all(&mut self, from: &[u8]) -> io::Result<()> {
        if from.len() > self.held.capacity() - self.held.len() {
            self.send()?;
            if from.len() >= self.held.capacity() {
                return self.out.write_all(from);
            }
        }
        self.held.extend_from_slice(from);
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.send()?;
        self.out.flush()
    }
}

impl<W: Write + Seek> Seek for Buffered<W> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.send()?;
        self.out.seek(to)
    }
}

/// Held by the tests that promise most of the memory, and by those that a
/// frame waiting for it would fail: the promises are the whole process's.
#[cfg(test)]
pub(crate) static ALONE: Mutex<()> = Mutex::new(());

/// For tests: a promise of `bytes`, whether there are so many or not.
#[cfg(test)]
pub(crate) fn made_up(bytes: u128) -> Room {
    *promised() += bytes;
    Room(bytes, None, None)
}

/// For tests that disturb others: the ignored test `name` in a process of its own.
#[cfg(test)]
pub(crate) fn by_itself(name: &str) {
    let mut run = std::process::Command::new(std::env::current_exe().unwrap());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut run, 0x0800_0000); // CREATE_NO_WINDOW
    let out = run.args(["--exact", "--ignored", name]).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && said.contains(" 1 passed"), "{said}{}", String::from_utf8_lossy(&out.stderr));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// Nothing is written to what is asked for, so an optimizer may leave the asking out and say yes.
    /// (In a process of its own: a large request that is refused while a decoder is at work stops
    /// all work there is, also that of the tests beside it. So on three of GitHub's Linux machines.)
    #[test]
    fn what_no_pc_has_is_not_to_be_had() {
        by_itself("room::tests::asked_for_what_no_pc_has");
    }

    #[test]
    #[ignore = "may stop all work: what_no_pc_has_is_not_to_be_had runs it"]
    fn asked_for_what_no_pc_has() {
        assert!(!to_be_had(std::hint::black_box(isize::MAX as u128)));
        assert!(to_be_had(1 << 20));
    }

    #[test]
    fn written_in_memory_as_in_a_file() {
        let (mut own, mut std) = (Written::default(), io::Cursor::new(Vec::new()));
        for out in [&mut own as &mut dyn Each, &mut std] {
            out.write_all(b"0123456789").unwrap();
            assert_eq!(out.seek(SeekFrom::Start(4)).unwrap(), 4);
            out.write_all(b"abcdefgh").unwrap();
            assert_eq!(out.seek(SeekFrom::End(3)).unwrap(), 15);
            out.write_all(b"x").unwrap();
            assert_eq!(out.seek(SeekFrom::Current(-15)).unwrap(), 1);
            out.write_all(b"yz").unwrap();
            assert!(out.seek(SeekFrom::Current(-9)).is_err());
        }
        trait Each: Write + Seek {}
        impl<T: Write + Seek> Each for T {}
        assert_eq!(own.bytes, std.into_inner());
    }

    /// Beside a frame that is promised and not written to yet, fewer decoders are begun
    /// and none refused, as long as one fits.
    #[cfg(unix)]
    #[test]
    fn decoders_beside_a_frame_not_written_to() {
        let mut run = std::process::Command::new(std::env::current_exe().unwrap());
        let out = run.args(["--exact", "--ignored", "--nocapture", "room::tests::beside_a_fresh_frame"]).output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains(" 1 passed"), "{said}{}", String::from_utf8_lossy(&out.stderr));
        print!("{said}");
    }

    /// (In a control group of `DFV_GROUP_MB`, or told so.)
    #[cfg(unix)]
    #[test]
    #[ignore = "holds the whole process to a limit: decoders_beside_a_frame_not_written_to runs it"]
    fn beside_a_fresh_frame() {
        let group = std::env::var("DFV_GROUP_MB").ok().map(|mb| mb.parse::<usize>().unwrap());
        for all in group.map_or(vec![200usize, 300, 400, 600], |mb| vec![mb]) {
            if group.is_none() {
                crate::sys::alloc::allow(all << 20);
            }
            let mut frame = std::hint::black_box(filled::<u8>(60 << 20).unwrap_or_else(|e| panic!("{all} MB: {e:?}")));
            let mut got = Vec::new();
            for each in [4u128, 8, 16, 40] {
                let (n, room) = for_decoders(32, each << 20, 0, &AtomicI32::new(0)).unwrap_or_else(|e| panic!("{all} MB, decoders of {each}: {e:?}"));
                // What it said can be had beside the frame, and most of it is used.
                assert!((n as u128 * each) as usize + 76 <= all, "{all} MB: {n} decoders of {each}");
                assert!(n == 32 || (n as u128 + 1) * each * 2 > all as u128 - 76, "{all} MB: only {n} decoders of {each}");
                drop(room);
                got.push((each, n));
            }
            println!("{all} MB, a frame of 60: (MB each, decoders) {got:?}");
            // One that has no room is refused still.
            let e = for_decoders(32, (all as u128 - 60) << 20, 0, &AtomicI32::new(0)).err().expect("promised past the end");
            assert_eq!(e.kind, crate::ErrorKind::Memory);
            // Written to, the frame isn't counted twice.
            frame.fill(1);
            std::hint::black_box(&frame);
            let (n, _room) = for_decoders(32, 16 << 20, 0, &AtomicI32::new(0)).unwrap_or_else(|e| panic!("{all} MB, written: {e:?}"));
            // (A tenth is left to others where the first look tells of too little.)
            assert!(n <= got[2].1 + 1 && n * 4 >= got[2].1 * 3, "{all} MB: {n} decoders, {} before", got[2].1);
        }
    }

    /// A frame that waits for room finds it also when nobody says that there is some (P6-H1).
    #[test]
    fn a_frame_that_waits_looks_again_by_itself() {
        by_itself("room::tests::a_frame_that_waits");
    }

    #[test]
    #[ignore = "promises all memory: a_frame_that_waits_looks_again_by_itself runs it"]
    fn a_frame_that_waits() {
        let much = std::mem::ManuallyDrop::new(made_up(1 << 60));
        let (tell, told) = std::sync::mpsc::channel();
        let waits = std::thread::spawn(move || drop((beside(1 << 20), tell.send(()))));
        assert!(told.recv_timeout(Duration::from_millis(100)).is_err(), "there was room");
        *promised() -= much.0;
        let got = told.recv_timeout(Duration::from_secs(5));
        // (So that a failure ends, too.)
        ENDED.notify_all();
        waits.join().unwrap();
        assert!(got.is_ok(), "it waits for ever");
    }

    /// What takes the system long goes on another thread, the rest at once.
    #[test]
    fn who_cancels_does_not_wait_for_memory_to_go() {
        struct Tells(std::sync::mpsc::Sender<std::thread::ThreadId>);
        impl Drop for Tells {
            fn drop(&mut self) {
                let _ = self.0.send(std::thread::current().id());
            }
        }
        let goes_here = |bytes| {
            let (tell, told) = std::sync::mpsc::channel();
            given_back(Tells(tell), bytes);
            told.recv_timeout(Duration::from_secs(60)).expect("it never went") == std::thread::current().id()
        };
        assert!(goes_here(LONG - 1));
        assert!(!goes_here(LONG));
    }

    #[test]
    fn what_is_promised_is_not_promised_twice() {
        let _alone = ALONE.lock().unwrap_or_else(|p| p.into_inner());
        let go = AtomicI32::new(0);
        // Most of what there is: two of these never fit side by side.
        let most = (available_ram() as f64 * 0.6) as u128;
        let first = Room::take(most, &go).unwrap_or_else(|e| panic!("{e:?}"));
        let small = Room::take(1 << 20, &go).unwrap_or_else(|e| panic!("beside it: {e:?}"));
        drop(small);
        let e = Room::take(most, &AtomicI32::new(1)).err().expect("promised twice");
        assert_eq!(e.kind, crate::ErrorKind::Cancelled);
        // A task of the pool gets its answer at once.
        let e = dfv_core::api::pool_for(1).install(|| Room::take(most, &go).err()).expect("promised twice");
        assert_eq!(e.kind, crate::ErrorKind::Memory);
        // One that waits gets it when the first ends.
        let ended = std::thread::scope(|s| {
            let second = s.spawn(|| Room::take(most, &go).map(|_room| Instant::now()).map_err(|e| e.kind));
            std::thread::sleep(Duration::from_millis(60));
            let ends = Instant::now();
            drop(first);
            second.join().unwrap().unwrap() - ends
        });
        assert!(ended < Duration::from_secs(2), "{ended:?}");
        // (Other tests' decoders may hold theirs.)
        assert!(*promised() < most / 2);
        // Never more than there is, whoever asks.
        assert_eq!(Room::take(1 << 60, &go).err().map(|e| e.kind), Some(crate::ErrorKind::Memory));
    }
}
