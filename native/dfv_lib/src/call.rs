//! One call: its options, its picture, its turn beside the others, and the work.

use std::path::Path;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::OnceLock;

use dfv_engine::budget::worker_count;
use dfv_engine::Budget;
use dfv_jobs::gate::{Gate, Share};
use dfv_jobs::options::{self, Ask, Route};
use dfv_jobs::service::{self, Code, Fault, Grant, Limits, Looked};
use dfv_jobs::{stop, trace};

use crate::place::{Folder, Source};
use crate::{host, Input, Output};

/// What is asked for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum What {
    Info,
    Thumbnail,
    Convert,
    /// A thumbnail's pixels.
    Pixels,
}

/// None but the memory: the files are the program's own.
const LIMITS: Limits = Limits { pixels: u64::MAX, out_pixels: u64::MAX };

/// What only the library has beside the options of `dfv_jobs::options`.
#[derive(Debug, Default, PartialEq, Eq)]
struct Mine {
    threads: Option<usize>,
    /// Bytes.
    memory: Option<u64>,
}

/// The library's own options taken out of `query`, and what is left of it.
fn own(query: &str, what: What) -> Result<(Mine, String), Fault> {
    let bad = |said: String| Fault::new(Code::BadRequest, said);
    let (mut mine, mut rest) = (Mine::default(), Vec::new());
    for part in query.split('&') {
        let (name, value) = part.split_once('=').unwrap_or((part, ""));
        let number = |most: u64| {
            let n = Some(value).filter(|v| v.bytes().all(|b| b.is_ascii_digit())).and_then(|v| v.parse().ok());
            n.filter(|n| (1..=most).contains(n)).ok_or_else(|| bad(format!("{name} is a whole number from 1 to {most}.")))
        };
        let twice = match name {
            "threads" => mine.threads.replace(number(1024)? as usize).is_some(),
            "memory_mb" => mine.memory.replace(number(1 << 30)? << 20).is_some(),
            "format" | "quality" if what == What::Pixels => return Err(bad(format!("Pixels have no {name}."))),
            _ => {
                rest.push(part);
                false
            }
        };
        if twice {
            return Err(bad(format!("{name} is there twice.")));
        }
    }
    Ok((mine, rest.join("&")))
}

/// The stack of the work: as much as a program's first thread has. Other threads have less, web
/// servers' 256 KB, and the readers of some kinds take more than that. (Windows then ends the
/// program with 0xC00000FD, or with 0xC0000374, "heap corruption", if it was in its own heap
/// functions: no fault of the heap, 2027-01-02.)
const STACK: usize = 8 << 20;

/// `work` on a thread of its own, which the caller waits for.
pub fn with_stack<T: Send>(work: impl FnOnce() -> Result<T, Fault> + Send) -> Result<T, Fault> {
    std::thread::scope(|scope| {
        let worker = std::thread::Builder::new().name("deepfield".into()).stack_size(STACK).spawn_scoped(scope, work);
        let worker = worker.map_err(|e| Fault::new(Code::NoMemory, format!("There is no room for another thread ({e}).")))?;
        worker.join().unwrap_or_else(|why| std::panic::resume_unwind(why))
    })
}

pub fn call(what: What, input: Input, options: &str, stop: &AtomicI32) -> Result<Output, Fault> {
    let (mine, query) = own(options, what)?;
    let route = match what {
        What::Info => Route::Info,
        What::Convert => Route::Convert,
        What::Thumbnail | What::Pixels => Route::Thumbnail,
    };
    let ask = options::parse(route, &query)?;
    host::ready()?;
    with_stack(|| done(what, input, &ask, &mine, stop))
}

fn done(what: What, input: Input, ask: &Ask, mine: &Mine, stop: &AtomicI32) -> Result<Output, Fault> {
    let source = match input {
        Input::Path(path) => Source::file(path.into()),
        Input::Bytes(data) => Source::bytes(data, ask.ext.as_deref()).map_err(|e| no_place(&e))?,
    };
    if what == What::Info {
        return Ok(Output::json(service::info(&source.path, ask.ext.as_deref())?));
    }
    made(what, &source.path, ask, mine, stop).map_err(|fault| if stop::asked(stop) { stopped() } else { fault })
}

fn made(what: What, input: &Path, ask: &Ask, mine: &Mine, stop: &AtomicI32) -> Result<Output, Fault> {
    let cores = mine.threads.unwrap_or(usize::MAX).min(worker_count());
    let most = mine.memory.unwrap_or(u64::MAX);
    let turn = Turn::new();
    let mut alone = false;
    loop {
        let now = Budget::now();
        let looked = service::look(input, ask, &LIMITS, Budget { ram: now.ram.min(most), workers: cores })?;
        let needs = looked.needs(cores, turn.others());
        // (One that may take no more than `most` counts for no more.)
        let share = Share { memory: needs.share.memory.min(most), sees: needs.share.sees.min(most), ..needs.share };
        let share = if alone { Share::ALL } else { share };
        let Some(pass) = gate().enter_while(turn.place, share, &|| !stop::asked(stop)) else { return Err(stopped()) };
        let grant = Grant { memory: pass.memory.min(most), threads: needs.threads.clamp(1, cores), beside: pass.beside };
        match work(what, looked, grant, stop) {
            // (What the others had may be what was missing.)
            Err(fault) if fault.code == Code::NoMemory && pass.beside && !alone => alone = true,
            done => return done,
        }
    }
}

fn work(what: What, looked: Looked, grant: Grant, stop: &AtomicI32) -> Result<Output, Fault> {
    if what == What::Pixels {
        let made = service::pixels(looked, grant, stop)?;
        return Ok(Output::picture(made.rgba, made.width, made.height, "application/octet-stream", made.note));
    }
    let folder = Folder::new().map_err(|e| no_place(&e))?;
    let out = folder.path().join("made");
    let made = service::make(looked, &out, grant, stop)?;
    let data = std::fs::read(&out).map_err(|e| no_place(&e))?;
    Ok(Output::picture(data, made.width, made.height, made.mime, made.note))
}

fn stopped() -> Fault {
    Fault::new(Code::Timeout, "Stopped.")
}

/// The system had no place for a file of ours.
fn no_place(e: &std::io::Error) -> Fault {
    Fault::new(Code::NoMemory, format!("There is no room for a temporary file ({e})."))
}

/// All calls of the process share its memory and cores.
fn gate() -> &'static Gate<'static> {
    static NEVER: AtomicI32 = AtomicI32::new(0);
    static GATE: OnceLock<Gate> = OnceLock::new();
    // (What the program had before is its own. 0 would say that all it has is ours.)
    GATE.get_or_init(|| Gate::new(None, trace::memory_now().unwrap_or(0).max(1), worker_count(), &NEVER))
}

/// A call's place among those that are going on.
struct Turn {
    place: usize,
}

static GOING_ON: AtomicUsize = AtomicUsize::new(0);

impl Turn {
    fn new() -> Turn {
        static PLACES: AtomicUsize = AtomicUsize::new(0);
        GOING_ON.fetch_add(1, Ordering::Relaxed);
        Turn { place: PLACES.fetch_add(1, Ordering::Relaxed) }
    }

    fn others(&self) -> usize {
        GOING_ON.load(Ordering::Relaxed).saturating_sub(1)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        GOING_ON.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_librarys_own_options() {
        let all = own("width=20&threads=3&memory_mb=500&name=a%26b", What::Thumbnail).unwrap();
        assert_eq!(all, (Mine { threads: Some(3), memory: Some(500 << 20) }, "width=20&name=a%26b".into()));
        assert_eq!(own("", What::Info).unwrap(), (Mine::default(), String::new()));
        for bad in ["threads=0", "threads=", "threads", "threads=+2", "threads=2000", "memory_mb=1.5", "threads=1&threads=1", "memory_mb=99999999999999999999"] {
            assert_eq!(own(bad, What::Convert).unwrap_err().code, Code::BadRequest, "{bad}");
        }
        assert!(own("format=png", What::Convert).is_ok());
        assert!(own("format=png", What::Pixels).is_err() && own("quality=3", What::Pixels).is_err());
    }
}
