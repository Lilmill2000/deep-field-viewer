//! A picture too big for the memory, as rows for a writer (PHASE6_DESIGN 4.4
//! and its note of P6-E1).
//!
//! `Parts` has an address for every row of a crop, but memory only behind those
//! in use. Rows are decoded from the file where they are first asked for
//! (`need`), by the writer's own task, a unit of about 2 MB at a time, and given
//! back once every task that is to read them has (`read`). So the writers run
//! as they do from a picture in memory, make the same files, and take what
//! their tasks have in hand: a few units for each thread.

use std::ptr::NonNull;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

use dfv_core::api::{self, CoreError};

use super::cancelled;
use super::follow::Source;
use super::geometry::{threads_arg, ResizeCall};
use super::progress::{Meter, Told};
use crate::colour::ToSrgb;
use crate::error::Error;
use crate::messages;
use crate::store::Fill;
use crate::sys;
use crate::work::run_tasks;

/// A crop of a picture: x, y, w, h.
pub(super) type Crop = (u32, u32, u32, u32);

/// A picture that is read a few rows at a time.
#[derive(Clone, Copy)]
pub(super) struct Rows<'a> {
    pub fill: &'a dyn Fill,
    pub size: (u32, u32),
    /// The rows of a call of `fill` (`Fill::unit`).
    pub unit: u32,
}

/// Addresses for so many bytes.
struct Space {
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: plain memory; who reads and writes which part is `Parts`' business.
unsafe impl Send for Space {}
unsafe impl Sync for Space {}

impl Drop for Space {
    fn drop(&mut self) {
        // SAFETY: `sys::reserve`'s, given back once.
        unsafe { sys::unreserve(self.ptr.as_ptr(), self.len) }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Out,
    /// Being decoded, or being given back.
    Busy,
    In,
}

#[derive(Clone, Copy)]
struct Unit {
    state: State,
    /// The tasks that are still to read of it.
    reads: u32,
}

pub(super) struct Parts<'a> {
    rows: Rows<'a>,
    crop: Crop,
    to_srgb: Option<&'a ToSrgb>,
    space: Space,
    /// The first unit the crop has part of, and all of them from there on.
    first: u32,
    units: Mutex<Vec<Unit>>,
    changed: Condvar,
    failed: Mutex<Option<Error>>,
    cancel: &'a AtomicI32,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn no_memory() -> Error {
    Error::memory(messages::NO_MEMORY_SAVE)
}

/// A unit that is being decoded: if that never ends well, whoever waits is told.
struct Coming<'a, 'b>(&'a Parts<'b>, usize);

impl Drop for Coming<'_, '_> {
    fn drop(&mut self) {
        lock(&self.0.failed).get_or_insert_with(|| Error::internal("the rows of a picture could not be decoded"));
        lock(&self.0.units)[self.1].state = State::Out;
        self.0.changed.notify_all();
    }
}

impl<'a> Parts<'a> {
    pub(super) fn new(rows: Rows<'a>, crop: Crop, to_srgb: Option<&'a ToSrgb>, cancel: &'a AtomicI32) -> Result<Parts<'a>, Error> {
        let (_, y, w, h) = crop;
        let len = (w as usize * 3).checked_mul(h as usize).filter(|&n| n > 0 && n <= isize::MAX as usize).ok_or_else(no_memory)?;
        let ptr = NonNull::new(sys::reserve(len).map_err(|_| no_memory())?).ok_or_else(no_memory)?;
        let first = y / rows.unit;
        let count = (y + h - 1) / rows.unit - first + 1;
        Ok(Parts {
            rows,
            crop,
            to_srgb,
            space: Space { ptr, len },
            first,
            units: Mutex::new(vec![Unit { state: State::Out, reads: 0 }; count as usize]),
            changed: Condvar::new(),
            failed: Mutex::new(None),
            cancel,
        })
    }

    /// Why rows could not be had, if that is why the writer stopped.
    pub(super) fn failure(&self) -> Option<Error> {
        lock(&self.failed).take()
    }

    /// Bytes of a row.
    fn row(&self) -> usize {
        self.crop.2 as usize * 3
    }

    /// The units that rows `y0..y1` lie in.
    fn units_of(&self, y0: u32, y1: u32) -> std::ops::Range<usize> {
        let at = |y: u32| ((self.crop.1 + y) / self.rows.unit - self.first) as usize;
        at(y0)..at(y1 - 1) + 1
    }

    /// The rows of the crop that lie in unit `u`.
    fn rows_of(&self, u: usize) -> (u32, u32) {
        let (_, y, _, h) = self.crop;
        let from = (self.first + u as u32) as u64 * self.rows.unit as u64;
        let to = from + self.rows.unit as u64;
        (from.max(y as u64) as u32 - y, (to.min((y + h) as u64) as u32) - y)
    }

    /// Decode unit `u`, its rows where they belong of a crop that begins at `to`.
    ///
    /// # Safety
    /// The unit's rows of the crop at `to` may be written, by nobody else.
    unsafe fn decode(&self, u: usize, to: *mut u8) -> Result<(), Error> {
        let ((x, y, w, _), row) = (self.crop, self.row());
        let (a, b) = self.rows_of(u);
        // SAFETY: the caller's promise.
        let out = unsafe { std::slice::from_raw_parts_mut(to.add(a as usize * row), (b - a) as usize * row) };
        let (sw, sh) = self.rows.size;
        let from = (self.first + u as u32) * self.rows.unit;
        let upto = sh.min(from + self.rows.unit);
        if (x, w) == (0, sw) && (from, upto) == (y + a, y + b) {
            self.rows.fill.fill_or_stop(out, row, from, upto, self.cancel)?;
        } else {
            let whole = sw as usize * 3;
            let len = (upto - from) as usize * whole;
            let mut buf = Vec::new();
            buf.try_reserve_exact(len).map_err(|_| no_memory())?;
            buf.resize(len, 0);
            self.rows.fill.fill_or_stop(&mut buf, whole, from, upto, self.cancel)?;
            let skip = (y + a - from) as usize * whole + x as usize * 3;
            for (to, from) in out.chunks_exact_mut(row).zip(buf[skip..].chunks(whole)) {
                to.copy_from_slice(&from[..row]);
            }
        }
        match self.to_srgb {
            Some(to_srgb) => to_srgb.convert(out),
            None => Ok(()),
        }
    }

    /// Unit `u`'s memory: its rows, with the pages they share with others.
    fn bytes_of(&self, u: usize) -> (*mut u8, usize) {
        let (a, b) = self.rows_of(u);
        // SAFETY: inside the space.
        (unsafe { self.space.ptr.as_ptr().add(a as usize * self.row()) }, (b - a) as usize * self.row())
    }

    /// Have the units `range` in memory: this thread decodes those that nobody
    /// has begun. False when they can't be had (`failure`), or to stop.
    fn bring(&self, range: std::ops::Range<usize>) -> bool {
        let mut units = lock(&self.units);
        loop {
            if cancelled(self.cancel) || lock(&self.failed).is_some() {
                return false;
            }
            if let Some(u) = range.clone().find(|&u| units[u].state == State::Out) {
                units[u].state = State::Busy;
                drop(units);
                let coming = Coming(self, u);
                let (ptr, len) = self.bytes_of(u);
                // SAFETY: inside the space; the unit is this thread's until it is In.
                let got = if unsafe { sys::commit(ptr, len) } {
                    unsafe { self.decode(u, self.space.ptr.as_ptr()) }
                } else {
                    Err(no_memory())
                };
                if let Err(e) = got {
                    lock(&self.failed).get_or_insert(e);
                    return false; // (`coming` tells the others)
                }
                std::mem::forget(coming);
                units = lock(&self.units);
                units[u].state = State::In;
                self.changed.notify_all();
            } else if range.clone().all(|u| units[u].state == State::In) {
                return true;
            } else {
                units = self.changed.wait_timeout(units, Duration::from_millis(10)).unwrap_or_else(|p| p.into_inner()).0;
            }
        }
    }

    /// Give back the memory of those of `range` that are in and `done` with.
    fn give_back(&self, range: std::ops::Range<usize>, done: impl Fn(&mut Unit) -> bool) {
        let mut units = lock(&self.units);
        for u in range {
            if !done(&mut units[u]) || units[u].state != State::In {
                continue;
            }
            units[u].state = State::Busy;
            drop(units);
            let (ptr, len) = self.bytes_of(u);
            // (Only its own whole pages: those at its ends may be its neighbours' too.)
            let page = sys::page();
            let (from, to) = ((ptr as usize).next_multiple_of(page), (ptr as usize + len) / page * page);
            if from < to {
                // SAFETY: inside the space, of a unit that nobody reads any more.
                unsafe { sys::decommit(ptr.add(from - ptr as usize), to - from) };
            }
            units = lock(&self.units);
            units[u].state = State::Out;
            self.changed.notify_all();
        }
    }

    /// `Source::fetch`, with `more` told of each unit that wasn't in before.
    fn fetch_told(&self, y0: u32, y1: u32, threads: usize, more: &(dyn Fn() + Sync)) -> Result<(), CoreError> {
        let units = self.units_of(y0, y1);
        let brought = run_tasks(units.len(), threads, self.cancel, |i| {
            let u = units.start + i;
            let new = lock(&self.units)[u].state != State::In;
            if !self.bring(u..u + 1) {
                return Err(Error::cancelled());
            }
            if new {
                more();
            }
            Ok(())
        });
        brought.map_err(|_| self.gone())
    }

    /// Every row, into `out`, packed.
    pub(super) fn all_into(&self, out: &mut [u8], threads: usize, told: Told) -> Result<(), Error> {
        let count = lock(&self.units).len();
        assert_eq!(out.len(), self.space.len);
        let (to, meter) = (out.as_mut_ptr() as usize, Meter::new(told, count as u64));
        run_tasks(count, threads, self.cancel, |u| {
            // SAFETY: `out` holds the crop, and each unit is one task's.
            unsafe { self.decode(u, to as *mut u8) }?;
            meter.add(1);
            Ok(())
        })
    }

    /// `call`'s resize of the crop (which is its `region`) into `out`, packed, a
    /// stretch at a time: the pixels of the whole made at once.
    pub(super) fn resize_into(&self, call: &ResizeCall, out: &mut [u8], threads: usize, told: Told) -> Result<(), CoreError> {
        let (_, _, w, h) = self.crop;
        let crop = call.crop.unwrap_or([0.0, 0.0, w as f64, h as f64]);
        let scale = (crop[3] / call.h as f64).max(1.0);
        // Rows of the source to go on by: enough for every thread to decode two
        // units, and to make little of those read for two stretches (three
        // output rows' worth each way).
        let most = ((64 << 20) / self.row()).max(1) as f64;
        let on = (self.rows.unit as f64 * 2.0 * threads as f64).max((48.0 * scale).min(most));
        let step = ((on / scale) as u32).max(1);
        // Of the bar, the reading has four fifths.
        let (units, read) = (lock(&self.units).len() as f64, AtomicU32::new(0));
        let told = |rows: f64| told(0.8 * read.load(Ordering::Relaxed) as f64 / units + 0.2 * rows / call.h as f64);
        for y in (0..call.h).step_by(step as usize) {
            let rows = (y, call.h.min(y + step));
            let (a, b) = api::resize_source_rows(h, crop[1], crop[3], call.h, rows);
            self.passed(a);
            self.fetch_told(a, b, threads, &|| {
                read.fetch_add(1, Ordering::Relaxed);
                told(rows.0 as f64);
            })?;
            let made = |x: f64| told(rows.0 as f64 + (rows.1 - rows.0) as f64 * x);
            // SAFETY: rows a..b are in, and stay until `passed`.
            unsafe {
                api::resize_rows(
                    self.space.ptr.as_ptr(), self.row(), w, h, crop, out, call.w as usize * 3, call.w, call.h, rows,
                    call.linear as u32, threads_arg(threads), self.cancel, Some(&made),
                )
            }?;
        }
        Ok(())
    }

    /// The answer when `bring` said no. (What it was is in `failure`.)
    fn gone(&self) -> CoreError {
        let code = if cancelled(self.cancel) { dfv_core::CANCELLED } else { dfv_core::ERR_IO };
        CoreError { code, message: "the picture's rows could not be read".into() }
    }
}

impl Source for Parts<'_> {
    fn made_anew(&self) -> bool {
        true
    }

    fn width(&self) -> u32 {
        self.crop.2
    }

    fn height(&self) -> u32 {
        self.crop.3
    }

    fn stride(&self) -> usize {
        self.row()
    }

    fn first_row(&self) -> *const u8 {
        self.space.ptr.as_ptr()
    }

    fn rows(&self, y0: u32, y1: u32) -> &[u8] {
        // SAFETY: inside the space; `need` or `fetch` has brought these rows,
        // which stay as they are until they are given back.
        unsafe { std::slice::from_raw_parts(self.first_row().add(y0 as usize * self.row()), (y1 - y0) as usize * self.row()) }
    }

    fn pass(&self, reads: &mut dyn Iterator<Item = (u32, u32)>) {
        let count = lock(&self.units).len();
        self.give_back(0..count, |_| true);
        let mut units = lock(&self.units);
        units.iter_mut().for_each(|u| u.reads = 0);
        for (y0, y1) in reads {
            units[self.units_of(y0, y1)].iter_mut().for_each(|u| u.reads += 1);
        }
    }

    fn need(&self, y0: u32, y1: u32) -> Result<(), CoreError> {
        if self.bring(self.units_of(y0, y1)) { Ok(()) } else { Err(self.gone()) }
    }

    fn read(&self, y0: u32, y1: u32) {
        self.give_back(self.units_of(y0, y1), |unit| {
            unit.reads = unit.reads.saturating_sub(1);
            unit.reads == 0
        });
    }

    fn fetch(&self, y0: u32, y1: u32, threads: usize) -> Result<(), CoreError> {
        self.fetch_told(y0, y1, threads, &|| ())
    }

    fn passed(&self, y: u32) {
        if y > 0 {
            let units = self.units_of(0, y);
            // (The one that row y may lie in stays.)
            let whole = self.rows_of(units.end - 1).1 <= y;
            self.give_back(units.start..units.end - !whole as usize, |_| true);
        }
    }
}
