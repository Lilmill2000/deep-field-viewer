//! Whose turn it is (ENGINE_DESIGN 4): a place on the disk for what comes, a worker, and
//! then, at `dfv_jobs::gate`, memory and cores. A picture that had too little of them
//! beside others is made once more by itself.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use dfv_jobs::gate::{Gate, Share};
use dfv_jobs::needs::{Needs, A_THREAD};
use dfv_jobs::options::{Ask, Route};
use dfv_jobs::service::{Code, Fault, Grant, Made};

use crate::config::Config;
use crate::worker::{Watched, Worker};
use crate::{http, jobdir, log};

/// With less than this free on the disk, a picture at work is given up.
const DISK: u64 = 512 << 20;
/// How often `watch` looks at the workers.
const WATCHES: Duration = Duration::from_millis(100);
/// How often somebody who waits looks whether that is still wanted.
const LOOKS: Duration = Duration::from_millis(50);
const NO_ROOM: &str = "There is no room on the server's disk. Try again later.";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Bytes that are free on the disk of `folder`.
pub fn disk_left(folder: &Path) -> u64 {
    dfv_engine::sys::disk_left(folder).unwrap_or(u64::MAX)
}

// -- The disk ------------------------------------------------------------------------------

/// Where bodies lie until a worker takes them. Nobody can list the folder, and their names
/// can't be guessed: a worker that isn't locked in well doesn't find them.
pub struct Spool {
    folder: PathBuf,
    most: u64,
    used: Mutex<u64>,
}

/// A body, on the disk for as long as this is there.
pub struct Spooled<'a> {
    spool: &'a Spool,
    pub path: PathBuf,
    pub file: File,
    bytes: u64,
}

impl Spool {
    /// In `work`, which is empty.
    pub fn new(work: &Path, most: u64) -> io::Result<Spool> {
        let folder = work.join("spool");
        DirBuilder::new().mode(0o300).create(&folder)?;
        Ok(Spool { folder, most, used: Mutex::new(0) })
    }

    /// Let the one in `work` be looked into again, which an earlier server left.
    pub fn open_up(work: &Path) -> bool {
        let folder = work.join("spool");
        let is = std::fs::symlink_metadata(&folder).is_ok_and(|is| is.is_dir());
        is && std::fs::set_permissions(folder, PermissionsExt::from_mode(0o700)).is_ok()
    }

    pub fn take(&self) -> Result<Spooled<'_>, Fault> {
        let failed = |e: io::Error| Fault::new(Code::NoMemory, format!("The file couldn't be put down: {e}"));
        let mut name = [0u8; 16];
        File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut name)).map_err(failed)?;
        let path = self.folder.join(format!("{:032x}", u128::from_ne_bytes(name)));
        let file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).map_err(failed)?;
        Ok(Spooled { spool: self, path, file, bytes: 0 })
    }

    fn free(&self) -> u64 {
        disk_left(&self.folder)
    }
}

impl Spooled<'_> {
    /// Whether there is room for so many more bytes. (They are somebody's only with `more`:
    /// one that is announced and doesn't come takes none from the others.)
    pub fn fits(&self, bytes: u64) -> Result<(), Fault> {
        self.room(&lock(&self.spool.used), bytes)
    }

    /// Room for so many more bytes, before they are written.
    pub fn more(&mut self, bytes: u64) -> Result<(), Fault> {
        let mut used = lock(&self.spool.used);
        self.room(&used, bytes)?;
        *used += bytes;
        self.bytes += bytes;
        Ok(())
    }

    fn room(&self, used: &u64, bytes: u64) -> Result<(), Fault> {
        // (What is used is no longer free: a quarter of both.)
        let most = self.spool.most.min(self.spool.free().saturating_add(*used) / 4);
        if used.saturating_add(bytes) > most { Err(Fault::new(Code::Busy, NO_ROOM)) } else { Ok(()) }
    }
}

impl Drop for Spooled<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        *lock(&self.spool.used) -= self.bytes;
    }
}

// -- The workers ---------------------------------------------------------------------------

/// The workers that live, and who gets one: in the order of their places.
pub struct Pool<W> {
    /// At once.
    most: usize,
    /// Of them, those that have a picture and no leave yet to work.
    ahead: usize,
    /// Those started before anybody wants one.
    spare: usize,
    /// Never two pictures at once.
    single: bool,
    state: Mutex<State<W>>,
    changed: Condvar,
}

struct State<W> {
    spare: Vec<W>,
    alive: usize,
    ahead: usize,
    pictures: usize,
    waiting: BTreeSet<usize>,
    ended: bool,
    /// Why the last one couldn't be started.
    trouble: Option<String>,
}

/// A worker for one picture.
pub struct Slot<'a, W> {
    pool: &'a Pool<W>,
    worker: Option<W>,
    ahead: bool,
}

impl<W> Pool<W> {
    pub fn new(most: usize, ahead: usize, spare: usize, single: bool) -> Pool<W> {
        let state = State { spare: Vec::new(), alive: 0, ahead: 0, pictures: 0, waiting: BTreeSet::new(), ended: false, trouble: None };
        Pool { most, ahead, spare, single, state: Mutex::new(state), changed: Condvar::new() }
    }

    /// Start workers when they are wanted, until `end`. For one thread, which lives as long
    /// as the server: they end with the one that started them.
    pub fn run(&self, start: &dyn Fn() -> io::Result<W>) {
        let mut s = lock(&self.state);
        loop {
            if s.ended {
                let spare = std::mem::take(&mut s.spare);
                s.alive -= spare.len();
                drop(s);
                return drop(spare);
            }
            let wanted = self.spare.max(s.waiting.len().min(self.ahead));
            if s.alive >= self.most || s.spare.len() >= wanted {
                s = self.changed.wait(s).unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            s.alive += 1;
            drop(s);
            let started = start();
            s = lock(&self.state);
            match started {
                Ok(worker) => {
                    s.spare.push(worker);
                    s.trouble = None;
                    self.changed.notify_all();
                }
                Err(e) => {
                    s.alive -= 1;
                    let trouble = e.to_string();
                    if s.trouble.as_ref() != Some(&trouble) {
                        log::line(&format!("no worker could be started: {trouble}"));
                    }
                    s.trouble = Some(trouble);
                    s = self.changed.wait_timeout(s, Duration::from_millis(200)).unwrap_or_else(PoisonError::into_inner).0;
                }
            }
        }
    }

    /// Start no more, and end those nobody has.
    pub fn end(&self) {
        lock(&self.state).ended = true;
        self.changed.notify_all();
    }

    pub fn trouble(&self) -> Option<String> {
        lock(&self.state).trouble.clone()
    }

    /// A worker for `place`, when those before it have theirs. None when `go_on` says no,
    /// which is asked every 50 ms.
    pub fn take(&self, place: usize, go_on: &dyn Fn() -> bool) -> Option<Slot<'_, W>> {
        let mut s = lock(&self.state);
        s.waiting.insert(place);
        self.changed.notify_all();
        loop {
            let goes_on = !s.ended && go_on();
            let turn = s.waiting.first() == Some(&place) && s.ahead < self.ahead && !(self.single && s.pictures > 0);
            let worker = if goes_on && turn { s.spare.pop() } else { None };
            if !goes_on || worker.is_some() {
                s.waiting.remove(&place);
                self.changed.notify_all();
            }
            if !goes_on {
                return None;
            }
            if let Some(worker) = worker {
                s.ahead += 1;
                s.pictures += 1;
                return Some(Slot { pool: self, worker: Some(worker), ahead: true });
            }
            s = self.changed.wait_timeout(s, LOOKS).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

impl<W> Slot<'_, W> {
    pub fn worker(&mut self) -> &mut W {
        self.worker.as_mut().expect("it is given away last")
    }

    /// It has leave to work: another one may look at its picture.
    fn granted(&mut self) {
        if std::mem::take(&mut self.ahead) {
            lock(&self.pool.state).ahead -= 1;
            self.pool.changed.notify_all();
        }
    }

    /// The worker itself. (It counts until the slot is gone.)
    pub fn out(&mut self) -> W {
        self.worker.take().expect("once")
    }
}

impl<W> Drop for Slot<'_, W> {
    fn drop(&mut self) {
        // (First it ends, then there is room for another one.)
        drop(self.worker.take());
        self.granted();
        let mut s = lock(&self.pool.state);
        s.alive -= 1;
        s.pictures -= 1;
        self.pool.changed.notify_all();
    }
}

// -- The pictures --------------------------------------------------------------------------

/// For `/v1/status`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub working: usize,
    pub waiting: usize,
    /// Of the requests that reached a worker, each once.
    pub done: u64,
    pub failed: u64,
}

pub struct Queue {
    c: &'static Config,
    pub pool: Pool<Worker>,
    gate: Gate<'static>,
    /// 1: the server ends.
    ending: &'static AtomicI32,
    counts: Mutex<Counts>,
    /// Those that are made, or wait for it, by their places.
    jobs: Mutex<BTreeMap<usize, Job>>,
    /// There is one more.
    begun: Condvar,
    /// As `DISK`; less on a disk that never had so much.
    disk: u64,
    /// Nobody else uses the folder while this is open (`jobdir::take`).
    work: File,
}

/// What `watch` has to know of a picture.
struct Job {
    client: i32,
    nudge: bool,
    /// From the moment it has the picture.
    worker: Option<Watched>,
    /// Why `watch` has ended it.
    ended: Option<Fault>,
}

/// What is to be made.
pub struct Picture<'a> {
    /// Its place in line, a number of its own.
    pub place: usize,
    pub ask: &'a Ask,
    pub file: &'a Path,
    pub client: BorrowedFd<'a>,
    /// Whether the client knows "100 Continue" (`http::nudge`).
    pub goes_on: bool,
}

/// How long it waited, was looked at, and was worked on.
#[derive(Clone, Copy, Debug, Default)]
pub struct Times {
    pub queue: Duration,
    pub look: Duration,
    pub work: Duration,
}

/// Leave to be in line; ends when dropped.
pub struct Ticket<'a> {
    queue: &'a Queue,
    working: bool,
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        self.works(false);
        lock(&self.queue.counts).waiting -= 1;
    }
}

impl Ticket<'_> {
    fn works(&mut self, now: bool) {
        if std::mem::replace(&mut self.working, now) != now {
            let mut counts = lock(&self.queue.counts);
            let (from, to) = if now { (1, 0) } else { (0, 1) };
            counts.waiting = counts.waiting + to - from;
            counts.working = counts.working + from - to;
        }
    }
}

impl Queue {
    /// `weaker`: the workers aren't locked in as they should be, so there is never more
    /// than one picture with them.
    pub fn new(c: &'static Config, work: File, weaker: bool, ending: &'static AtomicI32) -> Queue {
        let jobs = if weaker { 1 } else { c.jobs };
        // (One that looks at its picture takes up to `A_THREAD`, before the gate counts it.)
        let ahead = if jobs == 1 { 1 } else { (jobs / 4).max(2) };
        let memory = c.memory.saturating_sub(A_THREAD * ahead as u64).max(c.memory / 2);
        let disk = DISK.min(disk_left(&c.work) / 4);
        Queue {
            c,
            pool: Pool::new(jobs + 2, ahead, c.spare, weaker),
            gate: Gate::new(Some(memory), 0, jobs, ending),
            ending,
            counts: Mutex::default(),
            jobs: Mutex::default(),
            begun: Condvar::new(),
            disk,
            work,
        }
    }

    /// How many are made at once.
    pub fn jobs(&self) -> usize {
        self.pool.most - 2
    }

    pub fn counts(&self) -> Counts {
        *lock(&self.counts)
    }

    fn ends(&self) -> bool {
        self.ending.load(Ordering::Acquire) != 0
    }

    /// A place in the queue, before the picture is taken from the client.
    pub fn enter(&self) -> Result<Ticket<'_>, Fault> {
        let mut counts = lock(&self.counts);
        if self.ends() {
            return Err(Fault::new(Code::Busy, "The server is being stopped."));
        }
        if counts.waiting >= self.c.queue {
            return Err(Fault::new(Code::Busy, format!("{} pictures are waiting already. Try again later.", counts.waiting)));
        }
        counts.waiting += 1;
        Ok(Ticket { queue: self, working: false })
    }

    /// Have it made.
    pub fn make(&self, ticket: &mut Ticket, p: &Picture) -> (Result<(Made, File), Fault>, Times) {
        let job = Job { client: p.client.as_raw_fd(), nudge: p.goes_on, worker: None, ended: None };
        lock(&self.jobs).insert(p.place, job);
        self.begun.notify_all();
        let mut made = Making { queue: self, p, times: Times::default(), reached: false, line: p.ask.to_line() };
        let mut done = made.watched(ticket, false);
        // (Refused memory beside others, or given too little: now with all there is.)
        if matches!(&done, Err(fault) if fault.code == Code::NoMemory) && made.reached && self.ended(p.place).is_none() && !made.left().is_zero() {
            ticket.works(false);
            log::line(&format!("{} is made once more, by itself: there was too little memory for it", p.place));
            done = made.watched(ticket, true);
        }
        if let Some(why) = self.ended(p.place).filter(|_| done.is_err()) {
            done = Err(why);
        }
        ticket.works(false);
        lock(&self.jobs).remove(&p.place);
        if made.reached {
            let mut counts = lock(&self.counts);
            *if done.is_ok() { &mut counts.done } else { &mut counts.failed } += 1;
        }
        (done, made.times)
    }

    /// How many pictures there are besides the one that asks.
    fn others(&self) -> usize {
        let counts = self.counts();
        (counts.working + counts.waiting).saturating_sub(1)
    }

    /// Why `watch` has ended this one.
    fn ended(&self, place: usize) -> Option<Fault> {
        lock(&self.jobs).get(&place)?.ended.clone()
    }

    /// The end of the server: whoever is still at work is ended, and what lies in the folder
    /// is removed. `gone`: whether everybody has let go of it, which takes a moment.
    pub fn sweep(&self, gone: &dyn Fn() -> bool) {
        for job in lock(&self.jobs).values_mut() {
            job.ended = Some(Fault::new(Code::Busy, "The server is being stopped."));
            job.worker.iter().for_each(Watched::kill);
        }
        let until = Instant::now() + Duration::from_secs(1);
        while !gone() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        Spool::open_up(&self.c.work);
        if let Err(e) = jobdir::empty(self.work.as_fd()) {
            log::line(&format!("something is left in {}: {e}", self.c.work.display()));
        }
    }

    /// Look after the pictures at work, for as long as the server runs: ten times a second
    /// while there are any.
    pub fn watch(&self) -> ! {
        loop {
            {
                let mut jobs = lock(&self.jobs);
                while jobs.is_empty() {
                    jobs = self.begun.wait(jobs).unwrap_or_else(PoisonError::into_inner);
                }
            }
            self.look_after();
            std::thread::sleep(WATCHES);
        }
    }

    /// Clients that may be gone are asked. A worker that has more than any picture needs is
    /// ended, and when the disk is nearly full the one that fills it.
    fn look_after(&self) {
        let mut jobs = lock(&self.jobs);
        for job in jobs.values_mut().filter(|job| job.nudge) {
            // SAFETY: who waits for the picture has the socket, and takes the job out of
            // the list before closing it.
            let client = unsafe { BorrowedFd::borrow_raw(job.client) };
            if http::silent(client) {
                http::nudge(client);
                job.nudge = false;
            }
        }
        for (place, job) in jobs.iter_mut().filter(|(_, job)| job.ended.is_none()) {
            if let Some((worker, what)) = job.worker.as_ref().and_then(|worker| Some((worker, worker.too_much()?))) {
                log::line(&format!("the worker of {place} is ended: it has {what}"));
                worker.kill();
                job.ended = Some(Fault::new(Code::Crashed, "The picture could not be read: its reader took more than it may."));
            }
        }
        let free = disk_left(&self.c.work);
        // (One at a time: what it has is free only when it is gone.)
        if free >= self.disk || jobs.values().any(|job| job.ended.is_some() && job.worker.is_some()) {
            return;
        }
        // The one with the most on the disk, if that is more than a picture that was sent; else
        // the newest. (Files without a name aren't seen.)
        let size = |worker: &Watched| Some(worker.on_disk()).filter(|size| *size > self.c.max_body).unwrap_or(0);
        let fills = jobs.iter().filter_map(|(place, job)| Some((size(job.worker.as_ref()?), *place))).max();
        if let Some((job, place)) = fills.and_then(|(_, place)| Some((jobs.get_mut(&place)?, place))) {
            log::line(&format!("{} MB are left on the disk: {place} is given up", free >> 20));
            job.ended = Some(Fault::new(Code::NoMemory, NO_ROOM));
            job.worker.iter().for_each(Watched::kill);
        }
    }
}

/// A picture on its way.
struct Making<'a> {
    queue: &'a Queue,
    p: &'a Picture<'a>,
    times: Times,
    /// A worker had it.
    reached: bool,
    line: String,
}

impl Making<'_> {
    /// What is left of the time for the work on it. (Both tries share it.)
    fn left(&self) -> Duration {
        let c = self.queue.c;
        let all = if self.p.ask.route == Route::Convert { c.convert_timeout } else { c.timeout };
        all.saturating_sub(self.times.look + self.times.work)
    }

    /// Wait for what `get` gets while it is told to go on.
    fn wait<T>(&mut self, get: impl FnOnce(&dyn Fn() -> bool) -> Option<T>) -> Result<T, Fault> {
        let (queue, client, from) = (self.queue, self.p.client, Instant::now());
        let left = queue.c.queue_timeout.saturating_sub(self.times.queue);
        let got = get(&|| !queue.ends() && from.elapsed() < left && !http::gone(client));
        self.times.queue += from.elapsed();
        got.ok_or_else(|| {
            if queue.ends() {
                Fault::new(Code::Busy, "The server is being stopped.")
            } else if http::gone(client) {
                Fault::new(Code::Timeout, "The client is gone.")
            } else if queue.pool.trouble().is_some() {
                Fault::new(Code::Busy, "The server can't start its workers. Its log says why.")
            } else {
                Fault::new(Code::Busy, format!("It wasn't its turn within {} seconds. Try again later.", queue.c.queue_timeout.as_secs()))
            }
        })
    }

    /// `once`, and its worker isn't there any more.
    fn watched(&mut self, ticket: &mut Ticket, alone: bool) -> Result<(Made, File), Fault> {
        let made = self.once(ticket, alone);
        if let Some(job) = lock(&self.queue.jobs).get_mut(&self.p.place) {
            job.worker = None;
        }
        made
    }

    fn once(&mut self, ticket: &mut Ticket, alone: bool) -> Result<(Made, File), Fault> {
        let (queue, p) = (self.queue, self.p);
        let mut slot = self.wait(|go_on| queue.pool.take(p.place, go_on))?;
        // By itself it has all there is from the first look on.
        let pass = if alone { Some(self.wait(|go_on| queue.gate.enter_while(p.place, Share::ALL, go_on))?) } else { None };
        slot.worker().folder().put(p.file, p.ask.ext.as_deref()).map_err(|e| {
            log::line(&format!("a picture couldn't be handed to its worker: {e}"));
            Fault::new(Code::Crashed, "The picture couldn't be handed to its worker.")
        })?;
        self.reached = true;
        if let Some(job) = lock(&queue.jobs).get_mut(&p.place) {
            job.worker = Watched::of(slot.worker());
        }
        let others = if alone { 0 } else { queue.others() };
        slot.worker().others = others;
        if let Some(pass) = &pass {
            let more = slot.worker().look_with(pass.memory);
            more.map_err(|e| Fault::new(Code::Crashed, format!("The worker's limit couldn't be set: {e}")))?;
        }
        let from = Instant::now();
        let looked = slot.worker().look(&self.line, from + self.left(), p.client);
        self.times.look += from.elapsed();
        let Needs { share, threads, .. } = looked?;
        let pass = match pass {
            Some(pass) => pass,
            None => self.wait(|go_on| queue.gate.enter_while(p.place, share, go_on))?,
        };
        // (With others beside it no more than it was reckoned to need: they come later, too. Should
        // that be too little it is to say so, and not to leave its transparency out for it.)
        let beside = pass.beside || others > 0;
        let memory = if beside { pass.memory.min(share.sees.max(share.memory)) } else { pass.memory };
        slot.granted();
        ticket.works(true);
        let worker = slot.out();
        let from = Instant::now();
        let made = worker.go(Grant { memory, threads, beside }, from + self.left(), p.client);
        self.times.work += from.elapsed();
        made
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;
    use std::sync::atomic::AtomicUsize;

    /// A worker that counts those of its kind.
    struct One<'a>(&'a AtomicUsize);

    impl Drop for One<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn wait(done: impl Fn() -> bool) {
        let t = Instant::now();
        while !done() {
            assert!(t.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn never_more_workers_than_there_may_be() {
        for (most, ahead, spare, single) in [(4, 2, 1, false), (3, 1, 0, false), (10, 2, 2, false), (3, 1, 1, true)] {
            let (alive, looking, pictures, starts) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
            let pool = Pool::new(most, ahead, spare, single);
            std::thread::scope(|scope| {
                let (pool, alive) = (&pool, &alive);
                let start = || {
                    // (Now and then one can't be.)
                    if starts.fetch_add(1, Ordering::SeqCst) % 50 == 7 {
                        return Err(ErrorKind::OutOfMemory.into());
                    }
                    assert!(alive.fetch_add(1, Ordering::SeqCst) < most);
                    Ok(One(alive))
                };
                let runs = scope.spawn(move || pool.run(&start));
                let places = AtomicUsize::new(0);
                std::thread::scope(|scope| {
                    for thread in 0..12 {
                        let (places, looking, pictures) = (&places, &looking, &pictures);
                        scope.spawn(move || {
                            for i in 0..40 {
                                let mut slot = pool.take(places.fetch_add(1, Ordering::SeqCst), &|| true).unwrap();
                                assert!(looking.fetch_add(1, Ordering::SeqCst) < ahead);
                                assert!(!(pictures.fetch_add(1, Ordering::SeqCst) > 0 && single));
                                std::thread::yield_now();
                                looking.fetch_sub(1, Ordering::SeqCst);
                                if (i + thread) % 3 > 0 {
                                    slot.granted();
                                }
                                let worker = ((i + thread) % 3 == 1).then(|| slot.out());
                                pictures.fetch_sub(1, Ordering::SeqCst);
                                drop(worker);
                                drop(slot);
                            }
                        });
                    }
                });
                wait(|| alive.load(Ordering::SeqCst) == spare);
                pool.end();
                runs.join().unwrap();
            });
            assert_eq!(alive.load(Ordering::SeqCst), 0);
            let s = lock(&pool.state);
            assert_eq!((s.alive, s.ahead, s.pictures, s.waiting.len()), (0, 0, 0, 0));
        }
    }

    #[test]
    fn in_their_order_and_given_up() {
        let (alive, order) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
        let pool = Pool::new(1, 1, 0, false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                pool.run(&|| {
                    alive.fetch_add(1, Ordering::SeqCst);
                    Ok(One(&alive))
                })
            });
            let first = pool.take(0, &|| true).unwrap();
            for place in [3, 1, 2] {
                let (pool, order) = (&pool, &order);
                scope.spawn(move || {
                    let slot = pool.take(place, &|| true).unwrap();
                    lock(order).push(place);
                    drop(slot);
                });
                wait(|| lock(&pool.state).waiting.contains(&place));
            }
            let t = Instant::now();
            assert!(pool.take(0, &|| t.elapsed() < Duration::from_millis(60)).is_none(), "nobody waits for ever");
            assert!(t.elapsed() < Duration::from_secs(2));
            drop(first);
            wait(|| lock(&order).len() == 3);
            pool.end();
            assert!(pool.take(9, &|| true).is_none());
        });
        assert_eq!(*lock(&order), [1, 2, 3]);
    }

    #[test]
    fn room_on_the_disk() {
        use std::io::Write;
        let work = std::env::temp_dir().join(format!("dfv-spool-{}", std::process::id()));
        std::fs::create_dir(&work).unwrap();
        let spool = Spool::new(&work, 1000).unwrap();
        // SAFETY: only asks.
        if unsafe { libc::geteuid() } != 0 {
            assert!(std::fs::read_dir(work.join("spool")).is_err(), "nobody can list it");
        }
        let (mut a, mut b) = (spool.take().unwrap(), spool.take().unwrap());
        a.more(600).unwrap();
        a.file.write_all(&[1; 600]).unwrap();
        assert_eq!(b.more(401).unwrap_err().code, Code::Busy);
        assert_eq!(b.fits(401).unwrap_err().code, Code::Busy);
        b.fits(400).unwrap();
        b.more(400).unwrap();
        assert_eq!(b.more(1).unwrap_err().code, Code::Busy);
        let path = a.path.clone();
        assert!(path.exists());
        drop(a);
        assert!(!path.exists());
        b.more(600).unwrap();
        drop(b);
        assert_eq!(*lock(&spool.used), 0);
        drop(spool);
        std::fs::remove_dir(work.join("spool")).unwrap();
        std::fs::remove_dir(work).unwrap();
    }
}
