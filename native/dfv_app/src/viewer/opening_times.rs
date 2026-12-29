//! What the window's thread has to wait for while a picture opens (P6-N4): a
//! measurement for the design note, on the null window, in a process of its own that
//! is held to a few CPUs from outside
//! (`cargo test --release -- --ignored --exact ... --nocapture`). `DFV_PICS` names the
//! pictures, `;` between them.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::app_events::wheel;
use super::app_start::{tiff, Viewer};
use super::opener::Trigger;
use super::os::Mods;

const NONE: Mods = Mods { shift: false, ctrl: false };

fn ms(t: Duration) -> f64 {
    t.as_secs_f64() * 1e3
}

/// The median, the 95th of a hundred and the worst.
fn told(times: &mut [Duration]) -> String {
    times.sort();
    let Some(worst) = times.last() else { return "none".into() };
    let at = |share: usize| ms(times[(times.len() * share / 100).min(times.len() - 1)]);
    format!("{:.2} / {:.2} / {:.2}", at(50), at(95), ms(*worst))
}

/// Somebody who asks the window's thread for an answer every few ms, and goes before
/// everybody else, so that it is that thread's wait that is measured and not theirs.
struct Asks {
    on: Arc<AtomicBool>,
    waits: Arc<Mutex<Vec<Duration>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Asks {
    fn new(v: &Viewer) -> Asks {
        let (win, on, waits) = (v.win, Arc::new(AtomicBool::new(true)), Arc::new(Mutex::new(Vec::new())));
        let (theirs, list) = (on.clone(), waits.clone());
        let thread = std::thread::spawn(move || {
            #[cfg(windows)]
            // SAFETY: this thread's own pseudo-handle.
            unsafe {
                use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
            }
            while theirs.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(3));
                let began = Instant::now();
                win.ping();
                list.lock().unwrap().push(began.elapsed());
            }
        });
        Asks { on, waits, thread: Some(thread) }
    }

    fn since(&self) -> Vec<Duration> {
        std::mem::take(&mut self.waits.lock().unwrap())
    }

    fn end(mut self, v: &Viewer) {
        self.on.store(false, Ordering::Release);
        let thread = self.thread.take().unwrap();
        v.win.run(Duration::from_secs(5), || thread.is_finished());
        thread.join().unwrap();
    }
}

/// Each picture opened after a small one: left alone; with the wheel turned 60 times a
/// second; and left again for the next one 40 ms after it was asked for, three times.
#[test]
#[ignore = "a measurement"]
fn window_while_opening() {
    let pics: Vec<PathBuf> = std::env::var("DFV_PICS").expect("DFV_PICS").split(';').map(PathBuf::from).collect();
    let dir = std::env::temp_dir().join(format!("dfv-opening-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let small = dir.join("small.tif");
    std::fs::write(&small, tiff(60, 40, |_, _| [200, 30, 40])).unwrap();
    let rounds = std::env::var("DFV_ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(5);
    let v = Viewer::open(Some(small.clone()), (1920, 1080));
    v.until_shown("small.tif");
    let (win, asks) = (v.win, Asks::new(&v));
    win.seen(|s| s.blind = true);
    let quiet = || assert!(win.run(Duration::from_secs(20), || win.seen(|s| s.posted.is_empty() && s.invalid.is_empty())));
    let open = |path: &PathBuf| v.app(|a| a.open_path(path.clone(), Trigger::Open));
    for pic in &pics {
        let name = pic.file_name().unwrap().to_string_lossy().into_owned();
        let whole = || super::with_app(|a| a.picture.as_ref().is_some_and(|p| p.store.header().path == *pic) && a.loaded.is_some() && a.complete) == Some(true);
        for way in ["left alone", "zoomed", "paged"] {
            let (mut wholes, mut firsts, mut waits, mut things, mut inputs) = (vec![], vec![], vec![], vec![], vec![]);
            for round in 0..=rounds {
                open(&small);
                v.until_shown("small.tif");
                win.run(Duration::from_millis(30), || false);
                asks.since();
                win.seen(|s| s.took = Some(Vec::new()));
                let mut own = Vec::new();
                if way == "paged" {
                    for _ in 0..3 {
                        open(pic);
                        win.run(Duration::from_millis(40), || false);
                        open(&small);
                        win.run(Duration::from_millis(5), || false);
                    }
                }
                let began = Instant::now();
                open(pic);
                let mut first = None;
                let mut look = || {
                    let shown = super::with_app(|a| {
                        let here = a.picture.as_ref().is_some_and(|p| p.store.header().path == *pic);
                        here && a.frame_made && a.drawn.iter().filter(|d| d.load(Ordering::Relaxed)).count() * 10 > a.drawn.len()
                    });
                    if first.is_none() && shown == Some(true) {
                        first = Some(began.elapsed());
                    }
                    whole()
                };
                if way == "zoomed" {
                    let mut k = 0;
                    while !look() {
                        assert!(began.elapsed() < Duration::from_secs(20), "{name}");
                        let t = Instant::now();
                        wheel(win, 900, 500, if k / 6 % 2 == 0 { 120 } else { -120 }, NONE);
                        win.run(Duration::from_secs(5), || win.seen(|s| s.invalid.is_empty()));
                        own.push(t.elapsed());
                        win.run(Duration::from_millis(16).saturating_sub(t.elapsed()), || false);
                        k += 1;
                    }
                    let end = began.elapsed();
                    if round > 0 {
                        wholes.push(end);
                    }
                } else {
                    assert!(win.run(Duration::from_secs(20), &mut look), "{name}");
                    if round > 0 {
                        wholes.push(began.elapsed());
                    }
                }
                if round > 0 {
                    firsts.extend(first);
                    waits.extend(asks.since());
                    things.extend(win.seen(|s| s.took.take()).unwrap().into_iter().map(|t| t.0));
                    inputs.append(&mut own);
                }
                quiet();
            }
            // (For a script that puts the runs of two programs in turns together.)
            let raw = |times: &[Duration]| times.iter().map(|t| format!("{:.2}", ms(*t))).collect::<Vec<_>>().join(",");
            println!("RAW {name} {} {} {} {} {} {}", way.replace(' ', "_"), raw(&wholes), raw(&firsts), raw(&waits), raw(&things), raw(&inputs));
            println!("OPENING {name:16} {way:10} whole {:6.1}  first {:5.1}  | an answer {}  each thing {}  wheel to drawn {}",
                ms({ wholes.sort(); wholes[wholes.len() / 2] }), ms({ firsts.sort(); firsts.get(firsts.len() / 2).copied().unwrap_or_default() }),
                told(&mut waits), told(&mut things), told(&mut inputs));
        }
    }
    open(&small);
    v.until_shown("small.tif");
    asks.end(&v);
    v.end(dir);
}
