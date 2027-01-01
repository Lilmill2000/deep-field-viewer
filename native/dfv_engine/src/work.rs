//! Tasks on dfv_core's thread pool (design §4.5).
//!
//! The engine never starts a pool of its own: one would fight dfv_core's for
//! the cores. Nothing that waits on the pool (`api::png_decode`, the JPEG
//! `locate` scan) may run inside a task here, or a full pool would wait on
//! itself: run those from the thread that called `load`.

use std::any::Any;
use std::cell::Cell;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::error::{Error, ErrorKind};
use crate::messages;
use crate::room;
use crate::sys::spare;

// -- Workers by work (PHASE4_DESIGN 3.6, P4-4) -------------------------------------
//
// No step before the first frame grows with the number of cores: a step asks
// for as many workers as its work fills, each with at least the minimum
// below, never more than the decode workers. The pool's threads start only
// as steps ask for them (dfv_core's `pool_for`), so a small picture on a big
// PC wakes a handful of threads, not every core.

/// Canvas rows a drawing worker gets at least (`render::draw_canvas`,
/// `shift_into`): a 1000 x 700 canvas draws on 3 workers.
pub const DRAW_ROWS: usize = 256;
/// Source pixels a drawing worker averages at least when the picture is
/// drawn smaller than 1:1 (the area average reads every source pixel it
/// covers, so its work follows the source, not the canvas). Measured in P4-4
/// (console session): carina.png's first frame (78 MP into 900 x 640, from
/// level 0 while the decode runs) took 115 ms on the 3 workers its canvas
/// rows alone gave, against 4 ms before; photo.jpg (18 MP) drew in 7.3 ms on
/// 3 and in 3.7 ms on all of them. That set 4 Mi pixels a worker.
///
/// 16 Mi (FIX 2): on 32 CPUs, 4 Mi gave a maximised large.jpg (45 MP) 11
/// workers and carina.png 19, and every pool thread so started costs CPU
/// for the rest of the load, not only while it draws: large.jpg's pool
/// threads beyond the first four ran 11 to 26 ms of cycles each by 1 s
/// (inferred: rayon's wake-ups and spinning between tasks). Local console,
/// shipped mode, maximised, 6 interleaved runs, medians, 4 Mi / 16 Mi:
/// large.jpg 0.680 / 0.379 s of CPU (cycles), trace first paint 45.6 /
/// 44.4 ms, loaded 108.6 / 107.4, threads 28 / 16; carina.png 1.124 /
/// 0.936 s, first paint 43.8 / 40.3, loaded 119.7 / 117.0; photo.jpg
/// 0.164 / 0.146 s, first paint 37.0 / 35.7; fornax.tif first paint
/// 151.4 / 153.3, loaded 462.6 / 441.0. 8 Mi kept large.jpg at 0.476 s.
pub const DRAW_SOURCE_PX: usize = 16 << 20;
/// Frame rows a colour-conversion worker gets at least (`Convert::convert_frame`).
pub const COLOUR_ROWS: usize = 512;
/// Level-0 rows a level-building worker halves at least (the viewer's
/// bands). Levels are built after the first frame, below the picture's own
/// work: 1024 rows keeps an 18 MP photo on the threads its decode started
/// (4 workers) instead of starting more for a few milliseconds of halving.
pub const LEVEL_ROWS: usize = 1024;
/// Picture rows per stage-two worker of the two-stage JPEG decoder. Stage
/// one is serial and stage two needs about two workers to keep up with it
/// (GATE1 item 5: stage one 25 ms, stage two 40 ms of CPU on photo.jpg);
/// more only shorten the tail. Measured in P4-4 (RDP session, relative):
/// photo.jpg's decode ended at 46 ms on 4 pool threads, 42 on 6, 41 on 8
/// and 50 on 32, so 1024 rows (4 workers for photo.jpg) loses nothing.
pub const STAGE_TWO_ROWS: usize = 1024;
/// Bytes of decoded output per PNG decode thread (dfv_core's units inflate
/// to about 1 MiB each). 16 MiB (FIX 2, was 2 MiB): photo8.png and
/// photo16.png (54 MB of output each) get 4 threads instead of 16, and
/// screenshot.png (6 MB) one, so it takes dfv_core's serial road. Each
/// inflating thread keeps units of look-ahead in memory, and each pool
/// thread started costs CPU for the rest of the load (`DRAW_SOURCE_PX`).
/// Measured on 32 CPUs (local console, shipped mode,
/// maximised, 8 interleaved runs, medians): photo8.png loaded 58.8 / 53.6 ms,
/// 0.356 / 0.270 s of CPU (cycles), peak working set 156 / 99 MB; photo16.png
/// 66.4 / 59.9 ms, 0.486 / 0.314 s, 169 / 99 MB; screenshot.png 31.5 / 30.7 ms,
/// 76 / 17 MB peak private; carina.png 127.5 / 121.1 ms (233 MB: 15
/// threads against 16). 8 MiB kept more memory (123 and 126 MB) for no time;
/// 32 MiB (2 threads) loaded photo8.png at 75.8 ms. dfv_core chooses among
/// these threads (`road_for`, P4-14, P6-N3d): one is enough for a file that
/// compresses well, and on 2 CPUs for all below 128 MiB; on 32 that rule loaded
/// photo8.png at 91.7 ms and photo16.png at 104.5.
pub const PNG_BYTES: u64 = 16 << 20;
/// Threads a PNG of more than one thread starts with (`png_threads`): one
/// thread below `PNG_BYTES` of output, then at least this many, then one per
/// `PNG_BYTES`. FIX 2 check: `PNG_BYTES` alone gave a 3840 x 2160 PNG (25 MB)
/// 2 threads, against 12 before FIX 2, and it settled later. Local console,
/// shipped mode, maximised, startup_probe, 8 interleaved runs, medians
/// [quartiles], a 3840 x 2160 photo saved by Pillow, 2 / 4 threads: loaded
/// 52.2 [51.4-55.4] / 42.3 [40.2-44.4] ms, first paint 43.7 / 42.0, 0.21 /
/// 0.27 s of CPU (clock ticks), peak working set 85.7 / 85.7 MB; a first set
/// of 8 runs gave 50.4 / 37.9 ms loaded. Below `PNG_BYTES` one thread stays:
/// 2400 x 1300 and 2560 x 1440 (9 and 11 MB) were as soon on 1 thread as on
/// 3 in the second set (37.3 / 39.2 ms and 38.6 / 38.9 ms loaded) for less
/// CPU and memory; the first set had 2560 x 1440 at 35.3 / 31.5 ms, within
/// the spread of the two, so that range was left as FIX 2 set it.
pub const PNG_MIN_THREADS: usize = 4;

/// dfv_core threads for a PNG of `bytes` bytes of decoded output, at most
/// `cap`: 1 below `PNG_BYTES`, else at least `PNG_MIN_THREADS` and one per
/// `PNG_BYTES`.
pub fn png_threads(bytes: u64, cap: usize) -> usize {
    let n = if bytes < PNG_BYTES { 1 } else { (bytes.div_ceil(PNG_BYTES) as usize).max(PNG_MIN_THREADS) };
    n.clamp(1, cap.max(1))
}
/// Frame bytes per worker for a PNG this app wrote in slabs (each worker
/// inflates a slab of its own, `png::SlabPng`), for the first `SLAB_FEW`
/// workers; each one after has four times as much. P6-N4: 18 megapixels (14
/// slabs) load in 107 ms on 2 workers, 62 on 4, about 34 on 7, 31 on 14, and
/// the first rows are on the screen no later. A big one stops at eight, as
/// since FIX 2: with 16 and 28 of them carina_dfv.png (10800 x 7200, 57
/// slabs) was on the screen whole after 204 and 175 ms, not 254, but its
/// first rows after 132 and 147, not 96, and it took 33 and 81 MB more.
pub const SLAB_BYTES: usize = 8 << 20;
pub const SLAB_FEW: usize = 8;
/// Frame bytes per worker for a picture whose bands are copies of its file
/// (an uncompressed BMP, PHASE4_DESIGN 6.3). Measured in P4-9 (local
/// console, engine_bench, photo.bmp, 54 MB, 11 runs): 1 worker 27.5 ms,
/// 2 16.6, 4 10.5, 8 9.7, 28 9.7 ms; peak working set 58, 59, 62, 66 and
/// 107 MB (every band's file pages in use at once). 16 MiB gives photo.bmp
/// 4 workers.
pub const COPY_BYTES: usize = 16 << 20;

/// `ceil(units / per_worker)` workers, at least 1 and at most `cap` (at least 1).
pub fn workers_for_in(units: usize, per_worker: usize, cap: usize) -> usize {
    units.div_ceil(per_worker.max(1)).clamp(1, cap.max(1))
}

/// Workers for a PNG of ours whose slabs unpack to `bytes` (`SLAB_BYTES`).
pub fn slab_workers(bytes: usize, cap: usize) -> usize {
    workers_for_in(bytes, SLAB_BYTES, cap.min(SLAB_FEW)).max(workers_for_in(bytes, 4 * SLAB_BYTES, cap))
}

/// Workers for a step of `units` units of work with at least `per_worker`
/// each, capped by the decode workers (`worker_count()`, from the CPUs this
/// process may use).
pub fn workers_for(units: usize, per_worker: usize) -> usize {
    workers_for_in(units, per_worker, crate::budget::worker_count())
}

/// Drawing workers for a canvas of `rows` x `cols` device pixels drawn at
/// scale `t` (device pixels per source pixel of the level drawn from): by
/// the canvas's rows (`DRAW_ROWS`) or, below 1:1, by the source pixels the
/// area average reads (`DRAW_SOURCE_PX`), whichever asks for more; capped
/// by the decode workers.
pub fn draw_workers(rows: usize, cols: usize, t: f64) -> usize {
    draw_workers_in(rows, cols, t, crate::budget::worker_count())
}

/// `draw_workers` with the cap given.
pub fn draw_workers_in(rows: usize, cols: usize, t: f64, cap: usize) -> usize {
    let by_rows = workers_for_in(rows, DRAW_ROWS, cap);
    let source = if t > 0.0 && t < 1.0 {
        ((rows as f64) * (cols as f64) / (t * t)).min(usize::MAX as f64 / 2.0) as usize
    } else {
        0
    };
    by_rows.max(workers_for_in(source, DRAW_SOURCE_PX, cap))
}

/// Run `f(i)` for every `i` in `0..n`, handed out in order, on the calling
/// thread and up to `workers - 1` threads of dfv_core's pool. Nothing that
/// waits on the pool may run inside `f` (see the top of this file).
pub fn spread<F>(n: usize, workers: usize, f: F)
where
    F: Fn(usize) + Sync,
{
    let next = AtomicUsize::new(0);
    let one = || Some(next.fetch_add(1, Ordering::Relaxed)).filter(|&i| i < n);
    let work = || {
        while let Some(i) = one() {
            f(i);
        }
    };
    let workers = workers.clamp(1, n.max(1));
    if workers == 1 {
        return work();
    }
    let Some(lease) = dfv_core::api::pool_if(0) else { return work() };
    lease.in_place_scope(|s| {
        let mut helpers = 0;
        while let Some(i) = one() {
            // Helpers only on pool threads no other call holds: one spawned
            // beyond them waits for that call's tasks to end. Threads that are
            // given back meanwhile join in (many pictures at once: P6-B1).
            for _ in 0..lease.more((workers - 1 - helpers).min(n - 1 - i)) {
                helpers += 1;
                s.spawn(|_| work());
            }
            f(i);
        }
    });
}

/// `spread` on threads of its own instead of the pool's: for one who holds what a
/// task of the pool may be waiting for (a thread that waits in `spread` takes on
/// other tasks meanwhile, and would wait for itself).
pub(crate) fn spread_apart(n: usize, workers: usize, f: &(dyn Fn(usize) + Sync)) {
    let next = AtomicUsize::new(0);
    let work = || {
        while let Some(i) = Some(next.fetch_add(1, Ordering::Relaxed)).filter(|&i| i < n) {
            f(i);
        }
    };
    std::thread::scope(|s| {
        for _ in 1..workers.min(n) {
            // (Without another thread this one does it all.)
            let _ = dfv_core::api::room_for_a_helper().and_then(|()| std::thread::Builder::new().spawn_scoped(s, work));
        }
        work();
    });
}

// -- When the memory runs out (P6-W5) -----------------------------------------------
//
// A small request that the system refuses is answered from what is held back
// (`sys::spare`), and the work going on is told to stop by the flag a cancel sets.
// Whoever gives such a flag to the steps of some work runs it in one of these.

/// `f`, which stops when `flag` isn't 0; `says` when it was stopped because the
/// memory ran out, or may have been: what it made then isn't used either.
pub fn or_no_memory<T>(flag: &AtomicI32, says: &str, f: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    let work = spare::Work::on(flag);
    let done = unless_no_memory(says, f);
    if work.starved() { Err(Error::memory(says)) } else { done }
}

/// `f`, which nothing stops: what went wrong while memory was refused went wrong
/// for that, whatever a reader that didn't get its buffer made of it. (Nor is what it
/// made right when a piece had to be left out of it.)
pub fn unless_no_memory<T>(says: &str, f: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    let before = (spare::times(), room::left_out());
    let outer = BEGAN.replace(Some(before.0));
    let done = with_threads(f);
    BEGAN.set(outer);
    match done.unwrap_or_else(|| Err(Error::memory(says))) {
        Err(e) if may_be_memory(&e, before.0) => Err(Error::memory(says)),
        Err(e) if room::left_out() != before.1 && called_damaged(&e) => Err(Error::memory(says)),
        Ok(_) if room::left_out() != before.1 => Err(Error::memory(says)),
        done => done,
    }
}

thread_local! {
    /// `spare::times` as the `unless_no_memory` began that this thread is in.
    static BEGAN: Cell<Option<usize>> = const { Cell::new(None) };
}

/// A reader has failed, and another is asked for the picture: it may show it
/// otherwise, and so has no say when the first may have failed for want of memory.
/// (A C library that is refused some doesn't always say so.) What comes of it isn't
/// used then: `unless_no_memory` says why.
pub fn next_reader() {
    if BEGAN.get().is_some_and(|before| spare::times() != before) || spare::short() {
        room::leave_out();
    }
}

/// Whether `e` is what a reader makes of a library's "no memory", which nobody counts
/// (`room::leave_out` heard it), though there may be enough again by now. (P6-L8: a sound
/// DICOM file was called damaged, once, on Linux on Arm.)
fn called_damaged(e: &Error) -> bool {
    matches!(e.kind, ErrorKind::Unreadable | ErrorKind::Damaged)
}

/// Whether `e` may have come of memory that was refused: since `before`
/// (`spare::times`), or to a library, as there is next to none now.
pub fn may_be_memory(e: &Error, before: usize) -> bool {
    match e.kind {
        ErrorKind::TooBig | ErrorKind::Memory | ErrorKind::Cancelled => false,
        ErrorKind::FileNotFound | ErrorKind::Permission | ErrorKind::Os => spare::times() != before,
        _ => spare::times() != before || spare::short(),
    }
}

/// What `f` gives; None when the pool had not one thread for it (`NO_THREAD`).
pub fn with_threads<T>(f: impl FnOnce() -> T) -> Option<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(done) => Some(done),
        Err(panic) if panic.downcast_ref::<&str>() == Some(&dfv_core::api::NO_THREAD) => None,
        Err(panic) => resume_unwind(panic),
    }
}

/// The words of a panic, as an `Internal` error: a hostile file must not
/// take the program down. (That of a pool without a thread: no memory; and of
/// jxr-native, which has no other word for it.)
pub fn panic_error(panic: Box<dyn Any + Send>) -> Error {
    if panic.is::<jxr_native::NoMemory>() || panic.is::<flashraw::NoRoom>() {
        return Error::memory(messages::NO_MEMORY_TO_READ);
    }
    let what = panic
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a task stopped for a reason of its own".to_string());
    if what == dfv_core::api::NO_THREAD {
        return Error::memory(messages::NO_MEMORY_TO_READ);
    }
    Error::internal(format!("internal error in dfv_engine: {what}"))
}

/// Run `f(i)` for every `i` in `0..n` on dfv_core's pool, at most `workers`
/// at once, handing the indices out in order.
///
/// The first failure (or a cancel: `cancel` not 0) stops the tasks that have
/// not started. The error returned is that of the *lowest-numbered* task
/// that failed, as Python's `_wait` gets it by waiting for its futures in
/// task order (imaging.py:1417-1425): after a failure at `i`, indices above
/// `i` are no longer handed out, but those below it (all handed out already)
/// still run, and one of them may fail in turn. A panic in a task becomes
/// `ErrorKind::Internal`. With no failure and a cancel that stopped any
/// task, the result is `ErrorKind::Cancelled`.
pub fn run_tasks<F>(n: usize, workers: usize, cancel: &AtomicI32, f: F) -> Result<(), Error>
where
    F: Fn(usize) -> Result<(), Error> + Sync,
{
    run_ordered(n, None, workers, cancel, &f)
}

/// Bands at most this far apart in the first pass of a spread order
/// (`spread_order`, PHASE4_DESIGN 8.1).
pub const SPREAD: usize = 16;

/// The spread order of `n` tasks (PHASE4_DESIGN 8.1): every 16th first
/// (0, 16, 32, ...), then every 8th not given yet (8, 24, ...), then every
/// 4th, every 2nd, and the rest; each pass top to bottom. A permutation of
/// `0..n`.
pub fn spread_order(n: usize) -> Vec<usize> {
    let mut out = Vec::with_capacity(n);
    let mut step = SPREAD;
    loop {
        out.extend((0..n).step_by(step).filter(|i| step == SPREAD || i % (2 * step) != 0));
        if step == 1 {
            break;
        }
        step /= 2;
    }
    out
}

/// `run_tasks` with the indices handed out in `order` (a permutation of
/// `0..order.len()`, such as `spread_order`) instead of `0, 1, 2, ...`.
///
/// The error rule is `run_tasks`'s, by index, not by place in the order:
/// the error returned is that of the lowest-numbered task that failed. After
/// a failure at `i`, indices above `i` are no longer started, wherever they
/// come in the order, and every index below `i` still runs (those that come
/// later in the order are still handed out), so the lowest failing index
/// is the same as in index order whatever the order and the timing.
pub fn run_tasks_in<F>(order: &[usize], workers: usize, cancel: &AtomicI32, f: F) -> Result<(), Error>
where
    F: Fn(usize) -> Result<(), Error> + Sync,
{
    run_ordered(order.len(), Some(order), workers, cancel, &f)
}

thread_local! {
    /// What stops the tasks of which this thread does one.
    static STOP: Cell<Option<NonNull<AtomicI32>>> = const { Cell::new(None) };
}

/// Run `work`, a part of a task, with the flag that stops the tasks: for one
/// that takes long by itself.
pub(crate) fn with_stop<T>(work: impl FnOnce(&AtomicI32) -> T) -> T {
    let never = AtomicI32::new(0);
    match STOP.get() {
        // SAFETY: `run_ordered`, which this thread is in, borrows it, and takes it away before it ends.
        Some(stop) => work(unsafe { stop.as_ref() }),
        None => work(&never),
    }
}

/// Run `work`, which asks `stopped()`, on this thread, to be stopped by `stop`. (So an open
/// is, whose page may be the last of a million on a slow drive: `Cancelled` then.)
pub fn stopping<T>(stop: &AtomicI32, work: impl FnOnce() -> T) -> T {
    /// (Put back though `work` panics: `stop` is only borrowed.)
    struct Was(Option<NonNull<AtomicI32>>);
    impl Drop for Was {
        fn drop(&mut self) {
            STOP.set(self.0);
        }
    }
    let _was = Was(STOP.replace(Some(NonNull::from(stop))));
    work()
}

/// Whether the tasks of which this thread does one are to stop.
pub(crate) fn stopped() -> bool {
    with_stop(|stop| stop.load(Ordering::Relaxed) != 0)
}

/// (One for all tasks: built for each kind, every task's code would be in the
/// program twice.)
fn run_ordered(
    n: usize,
    order: Option<&[usize]>,
    workers: usize,
    cancel: &AtomicI32,
    f: &(dyn Fn(usize) -> Result<(), Error> + Sync),
) -> Result<(), Error> {
    if n == 0 {
        return Ok(());
    }
    let next = AtomicUsize::new(0);
    // Indices from `limit` on are not started: the lowest failure so far.
    let limit = AtomicUsize::new(n);
    let done = AtomicUsize::new(0);
    let failed: Mutex<Option<(usize, Error)>> = Mutex::new(None);
    let task = || loop {
        if cancel.load(Ordering::Relaxed) != 0 {
            break;
        }
        let p = next.fetch_add(1, Ordering::Relaxed);
        if p >= n {
            break;
        }
        let i = order.map_or(p, |o| o[p]);
        if i >= limit.load(Ordering::Acquire) {
            if order.is_none() {
                // In index order every index after this one is above it too.
                break;
            }
            continue;
        }
        let was = STOP.replace(Some(NonNull::from(cancel)));
        let result = match catch_unwind(AssertUnwindSafe(|| f(i))) {
            Ok(r) => r,
            Err(panic) => Err(panic_error(panic)),
        };
        STOP.set(was);
        match result {
            Ok(()) => {
                done.fetch_add(1, Ordering::Relaxed);
            }
            Err(e) => {
                limit.fetch_min(i, Ordering::AcqRel);
                let mut slot = failed.lock().unwrap_or_else(|p| p.into_inner());
                if slot.as_ref().is_none_or(|(j, _)| i < *j) {
                    *slot = Some((i, e));
                }
            }
        }
    };
    let workers = workers.clamp(1, n);
    // No need to wake a pool thread for work done one task at a time. (And
    // without one the caller does it all.)
    match (workers > 1).then(|| dfv_core::api::pool_if(workers)).flatten() {
        None => task(),
        Some(lease) => lease.in_place_scope(|s| {
            for _ in 0..workers {
                s.spawn(|_| task());
            }
        }),
    }
    if let Some((_, e)) = failed.into_inner().unwrap_or_else(|p| p.into_inner()) {
        return Err(e);
    }
    if done.load(Ordering::Relaxed) < n {
        return Err(Error::cancelled());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorKind;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    #[test]
    fn a_task_can_ask_whether_to_stop() {
        assert!(!stopped());
        let (outer, inner) = (AtomicI32::new(0), AtomicI32::new(0));
        run_tasks(3, 1, &outer, |i| {
            assert!(!stopped(), "{i}");
            // (Tasks in a task have a flag of their own.)
            let end = run_tasks(2, 1, &inner, |k| {
                inner.store(1, Ordering::Relaxed);
                assert!(stopped() && k == 0);
                Ok(())
            });
            assert!(end.is_err() && !stopped());
            inner.store(0, Ordering::Relaxed);
            Ok(())
        })
        .unwrap();
        let end = run_tasks(1, 1, &outer, |_| {
            outer.store(1, Ordering::Relaxed);
            if stopped() { Err(Error::cancelled()) } else { Ok(()) }
        });
        assert_eq!(end.unwrap_err().kind, crate::ErrorKind::Cancelled);
        assert!(!stopped());
    }

    #[test]
    fn workers_follow_the_work() {
        assert_eq!(workers_for_in(0, 256, 28), 1);
        assert_eq!(workers_for_in(1, 256, 28), 1);
        assert_eq!(workers_for_in(256, 256, 28), 1);
        assert_eq!(workers_for_in(257, 256, 28), 2);
        assert_eq!(workers_for_in(700, DRAW_ROWS, 28), 3);
        assert_eq!(workers_for_in(100_000, 256, 28), 28);
        assert_eq!(workers_for_in(100_000, 256, 2), 2);
        assert_eq!(workers_for_in(100, 0, 28), 28);
        assert_eq!(workers_for_in(100, 1, 0), 1);
        // photo.jpg (5202 x 3464): 4 stage-two workers on any PC with 5 CPUs or more.
        assert_eq!(workers_for_in(3464, STAGE_TWO_ROWS, 28), 4);
        // PNG threads (FIX 2): photo8.png's 54 MB of output on 4, screenshot.png's 6 MB on 1.
        assert_eq!(png_threads(5202 * 3464 * 3, 16), 4);
        assert_eq!(png_threads(1919 * 1079 * 3, 16), 1);
        // A 3840 x 2160 PNG (25 MB) on 4, not 2; carina.png (233 MB) on 14; capped.
        assert_eq!(png_threads(3840 * 2160 * 3, 16), 4);
        assert_eq!(png_threads(10800 * 7200 * 3, 16), 14);
        assert_eq!(png_threads(3840 * 2160 * 3, 2), 2);
        assert_eq!(png_threads(0, 0), 1);
        // carina_dfv.png's 57 slabs of 128 rows (FIX 2): 8 workers; 18 megapixels: 7.
        assert_eq!(slab_workers(10800 * 3 * 128 * 57, 28), 8);
        assert_eq!([28, 4, 2].map(|cap| slab_workers(5202 * 3 * 256 * 14, cap)), [7, 4, 2]);
        assert_eq!((slab_workers(1 << 20, 28), slab_workers(1 << 30, 28)), (1, 28));
        assert_eq!(workers_for(1, 1), 1);
        assert_eq!(workers_for(1 << 30, 1), crate::budget::worker_count());
    }

    #[test]
    fn drawing_workers_follow_the_source_below_one_to_one() {
        // 1:1 and above: the canvas's rows alone.
        assert_eq!(draw_workers_in(640, 900, 1.0, 28), 3);
        assert_eq!(draw_workers_in(640, 900, 4.0, 28), 3);
        assert_eq!(draw_workers_in(100, 900, 2.0, 28), 1);
        // photo.jpg (5202 x 3464) fitted into 900 x 640 (t 0.17): its 18 MP
        // ask for 2, the rows for 3.
        assert_eq!(draw_workers_in(600, 900, 0.1692, 28), 3);
        // carina.png (10800 x 7200) fitted (t 0.083): 78 MP, 5 workers.
        assert_eq!(draw_workers_in(600, 900, 0.0833, 28), 5);
        assert_eq!(draw_workers_in(600, 900, 0.0833, 2), 2);
        assert_eq!(draw_workers_in(0, 0, 0.5, 28), 1);
        assert_eq!(draw_workers_in(640, 900, 0.0, 28), 3);
        assert_eq!(draw_workers_in(640, 900, 1e-12, 28), 28);
    }

    #[test]
    fn spread_runs_every_index_once_on_at_most_its_workers() {
        for workers in [0, 1, 3, 64] {
            let ran: Vec<AtomicUsize> = (0..500).map(|_| AtomicUsize::new(0)).collect();
            let (now, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
            spread(500, workers, |i| {
                most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                ran[i].fetch_add(1, Ordering::Relaxed);
                now.fetch_sub(1, Ordering::SeqCst);
            });
            assert!(ran.iter().all(|c| c.load(Ordering::Relaxed) == 1), "workers {workers}");
            assert!(most.load(Ordering::SeqCst) <= workers.max(1), "workers {workers}");
        }
        spread(0, 4, |_| panic!("no index"));
    }

    #[test]
    fn every_index_runs_once() {
        let cancel = AtomicI32::new(0);
        for workers in [1, 3, 64] {
            let ran: Vec<AtomicUsize> = (0..1000).map(|_| AtomicUsize::new(0)).collect();
            run_tasks(1000, workers, &cancel, |i| {
                ran[i].fetch_add(1, Ordering::Relaxed);
                Ok(())
            })
            .unwrap();
            assert!(ran.iter().all(|c| c.load(Ordering::Relaxed) == 1), "workers {workers}");
        }
        run_tasks(0, 4, &cancel, |_| panic!("no task")).unwrap();
    }

    #[test]
    fn lowest_failing_index_wins() {
        // Task 7 fails at once, task 3 only after a while: Python's error is
        // still task 3's, and every task below 3 has run.
        let cancel = AtomicI32::new(0);
        let ran: Vec<AtomicBool> = (0..40).map(|_| AtomicBool::new(false)).collect();
        let e = run_tasks(40, 8, &cancel, |i| {
            ran[i].store(true, Ordering::SeqCst);
            match i {
                3 => {
                    std::thread::sleep(Duration::from_millis(60));
                    Err(Error::damaged("task 3"))
                }
                7 => Err(Error::damaged("task 7")),
                _ => Ok(()),
            }
        })
        .unwrap_err();
        assert_eq!(e.reason, "task 3");
        assert!((0..=3).all(|i| ran[i].load(Ordering::SeqCst)));
        // Which tasks above 3 ran depends on timing (any handed out before
        // a failure was seen still runs). On one worker, none does.
        let ran: Vec<AtomicBool> = (0..40).map(|_| AtomicBool::new(false)).collect();
        let e = run_tasks(40, 1, &cancel, |i| {
            ran[i].store(true, Ordering::SeqCst);
            if i == 3 || i == 7 {
                Err(Error::damaged(format!("task {i}")))
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert_eq!(e.reason, "task 3");
        let ran: Vec<bool> = ran.iter().map(|r| r.load(Ordering::SeqCst)).collect();
        assert_eq!(ran, (0..40).map(|i| i <= 3).collect::<Vec<_>>());
    }

    #[test]
    fn spread_order_passes() {
        assert_eq!(spread_order(0), Vec::<usize>::new());
        assert_eq!(spread_order(1), vec![0]);
        assert_eq!(spread_order(5), vec![0, 4, 2, 1, 3]);
        let o = spread_order(40);
        assert_eq!(
            o,
            vec![
                0, 16, 32, 8, 24, 4, 12, 20, 28, 36, 2, 6, 10, 14, 18, 22, 26, 30, 34, 38, 1, 3, 5, 7, 9, 11, 13, 15, 17,
                19, 21, 23, 25, 27, 29, 31, 33, 35, 37, 39
            ]
        );
        for n in [1, 2, 15, 16, 17, 157, 422, 1000] {
            let o = spread_order(n);
            let mut s = o.clone();
            s.sort_unstable();
            assert_eq!(s, (0..n).collect::<Vec<_>>(), "a permutation of 0..{n}");
            // Every pass of step s is in before any index of a deeper pass.
            let mut step = SPREAD;
            let mut at = 0;
            while step >= 1 {
                let pass = (0..n).filter(|i| i % step == 0).count();
                assert!(o[..pass].iter().all(|i| i % step == 0), "n {n} step {step}");
                assert!(pass >= at);
                at = pass;
                step /= 2;
            }
        }
    }

    #[test]
    fn ordered_tasks_run_once_in_their_order() {
        let cancel = AtomicI32::new(0);
        let order = spread_order(157);
        for workers in [1, 4, 64] {
            let ran: Vec<AtomicUsize> = (0..157).map(|_| AtomicUsize::new(0)).collect();
            let seen = Mutex::new(Vec::new());
            run_tasks_in(&order, workers, &cancel, |i| {
                ran[i].fetch_add(1, Ordering::Relaxed);
                seen.lock().unwrap().push(i);
                Ok(())
            })
            .unwrap();
            assert!(ran.iter().all(|c| c.load(Ordering::Relaxed) == 1), "workers {workers}");
            if workers == 1 {
                assert_eq!(*seen.lock().unwrap(), order);
            }
        }
        run_tasks_in(&[], 4, &cancel, |_| panic!("no task")).unwrap();
    }

    #[test]
    fn ordered_tasks_keep_the_lowest_failing_index() {
        // Index 40 fails first (it comes early in the spread order: the
        // first pass); 7 fails much later in the order. Index order's error
        // is 7's, and so is this one's: every index below 40 still runs,
        // whatever its place in the order.
        let cancel = AtomicI32::new(0);
        let order = spread_order(64);
        for workers in [1, 3, 16] {
            let ran: Vec<AtomicBool> = (0..64).map(|_| AtomicBool::new(false)).collect();
            let e = run_tasks_in(&order, workers, &cancel, |i| {
                ran[i].store(true, Ordering::SeqCst);
                match i {
                    7 | 40 | 41 => Err(Error::damaged(format!("task {i}"))),
                    _ => Ok(()),
                }
            })
            .unwrap_err();
            assert_eq!(e.reason, "task 7", "workers {workers}");
            assert!((0..=7).all(|i| ran[i].load(Ordering::SeqCst)), "workers {workers}");
            if workers == 1 {
                // On one worker nothing above the lowest failure seen so far starts.
                let ran: Vec<usize> = (0..64).filter(|&i| ran[i].load(Ordering::SeqCst)).collect();
                let want: Vec<usize> = order
                    .iter()
                    .copied()
                    .scan(usize::MAX, |low, i| {
                        let run = i < *low;
                        if run && [7, 40, 41].contains(&i) {
                            *low = i;
                        }
                        Some(run.then_some(i))
                    })
                    .flatten()
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect();
                assert_eq!(ran, want);
            }
        }
        // The same error as in index order.
        let e = run_tasks(64, 1, &cancel, |i| match i {
            7 | 40 | 41 => Err(Error::damaged(format!("task {i}"))),
            _ => Ok(()),
        })
        .unwrap_err();
        assert_eq!(e.reason, "task 7");
        // Cancelled before any start.
        let stop = AtomicI32::new(1);
        let e = run_tasks_in(&order, 4, &stop, |_| Ok(())).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled);
    }

    #[test]
    fn a_panic_becomes_internal() {
        let cancel = AtomicI32::new(0);
        let e = run_tasks(10, 4, &cancel, |i| {
            if i == 5 {
                panic!("bad marker at {i}");
            }
            Ok(())
        })
        .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Internal);
        assert_eq!(e.reason, "internal error in dfv_engine: bad marker at 5");
        let e = run_tasks(1, 1, &cancel, |_| std::panic::panic_any(42u8)).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Internal);
    }

    #[test]
    fn cancel_stops_what_has_not_started() {
        let cancel = AtomicI32::new(1);
        let ran = AtomicUsize::new(0);
        let e = run_tasks(10, 4, &cancel, |_| {
            ran.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
        .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled);
        assert_eq!(ran.load(Ordering::Relaxed), 0);

        let cancel = AtomicI32::new(0);
        let e = run_tasks(1000, 4, &cancel, |i| {
            ran.fetch_add(1, Ordering::Relaxed);
            if i == 10 {
                cancel.store(1, Ordering::Relaxed);
            } else if i > 10 {
                // Tasks that take a while, so that the ones started before the
                // cancel came can't have run far ahead of task 10.
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(())
        })
        .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled);
        // At most the tasks already under way when the cancel came.
        assert!(ran.load(Ordering::Relaxed) < 100, "{} ran", ran.load(Ordering::Relaxed));
    }
}
