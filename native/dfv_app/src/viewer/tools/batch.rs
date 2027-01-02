//! Several files, or a folder, dropped on the window with the panel open: the panel
//! offers to convert them all in its format, with their list and one button
//! (PHASE6_DESIGN 6.5). The work is the command line's (`crate::batch::work`, with
//! `find` before it): the same names, the same files, the same words for one that
//! can't be converted.
//!
//! A `Converter` is no tool, as `save::Saver` isn't: whoever has the panel hands it
//! what a tool hears, and shows its `Many` in the panel. What it does outside answers
//! `Told::Done(false)`: nobody needs to hear of it.
//!
//! - The folders are looked through on a thread of their own, and what was found is
//!   offered. Nothing is written before the button is pressed.
//! - They are saved in the folder "Converted" beside what was dropped first. A file that
//!   is there already stays (`--if-exists rename`), so no source is ever written over.
//! - If nothing can be saved there (a write-protected card), the pictures are offered
//!   again with why, to be saved in "Converted" in the user's own Pictures folder. If
//!   that is no good either, the button lets the user choose a folder.
//! - The whole pictures are converted: a crop box is that of one picture, and stays its.
//! - The viewer goes on meanwhile: nothing here is `busy`. The panel may be closed.
//! - Nothing of this is there, no thread and no timer, before files are dropped.

use std::cell::RefCell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dfv_engine::export::target;
use dfv_engine::meta::Remove;
use dfv_engine::paths::{long_path, short_path};
use dfv_engine::worker_count;

use super::close::{self, Choice};
use super::dialog::Dialog;
use super::model::Model;
use super::save::{lock, wished, Ahead};
use super::slot::{Desk, Progress, Told};
use super::words;
use crate::args::{Colour, Convert, Subsampling};
use crate::batch::{work, IfExists, Sum};
use crate::console;
use crate::find::{find, Folder, Found, Left};
use crate::names::Names;
use crate::trace::memory_now;
use crate::viewer::os::{self, Answer, Ask, Buttons, Msg, Win};
use crate::viewer::ui::host::Host;
use crate::viewer::ui::Tree;
use crate::viewer::words::APP_NAME;

/// How often it is told how far it is.
const EVERY: Duration = Duration::from_millis(100);
/// The button says something else once it is pressed: the second press of a double
/// click isn't meant for that.
const TWICE: Duration = Duration::from_millis(400);

/// What the panel shows of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Many {
    /// The pictures; or how far they are; or how it ended, with those that failed.
    pub list: String,
    /// Where they go, and how; empty once that is over.
    pub to: String,
    /// The button's words. Empty: there is nothing to press yet.
    pub button: String,
    /// Percent, while they are converted.
    pub percent: Option<u8>,
}

/// Whether a drop is one for the whole list: one file alone is opened. (The one thing
/// that is asked of a disk here: of a path the system has just shown.)
pub fn several(files: &[PathBuf]) -> bool {
    match files {
        [] => false,
        [one] => std::fs::metadata(long_path(one)).is_ok_and(|m| m.is_dir()),
        _ => true,
    }
}

/// Files that were dropped are looked through.
struct Looking {
    shared: Arc<Look>,
    out: PathBuf,
}

#[derive(Default)]
struct Look {
    stop: AtomicI32,
    so_far: AtomicUsize,
    end: Mutex<Option<Found>>,
}

impl Looking {
    fn start(win: Win, files: Vec<PathBuf>, out: PathBuf) -> Option<Looking> {
        let shared = Arc::new(Look::default());
        let (theirs, to) = (shared.clone(), out.clone());
        let look = move || {
            let files = sources(files, &to);
            let files: Vec<_> = files.into_iter().map(PathBuf::into_os_string).collect();
            let so_far = &mut |n| theirs.so_far.store(n, Ordering::Release);
            let found = catch_unwind(AssertUnwindSafe(|| find(&files, true, &to, &theirs.stop, so_far)));
            *lock(&theirs.end) = Some(found.unwrap_or_default());
            win.post(Msg::Tool);
        };
        std::thread::Builder::new().name("dfv-look".into()).spawn(look).ok()?;
        Some(Looking { shared, out })
    }
}

/// (Nobody waits for its thread, which writes nothing.)
impl Drop for Looking {
    fn drop(&mut self) {
        self.shared.stop.store(1, Ordering::Release);
    }
}

/// Without the folder they go to, `out`: what is dropped with all else in its folder has
/// the results of the last time. (By itself it is what was meant.)
fn sources(mut files: Vec<PathBuf>, out: &Path) -> Vec<PathBuf> {
    if files.len() > 1 {
        let named = |f: &Path| f.file_name().is_some_and(|n| n.eq_ignore_ascii_case(words::CONVERTED));
        let there = Folder::of(out);
        files.retain(|f| !(named(f) && there.is_some() && Folder::of(f) == there));
    }
    files
}

/// What was found, and where it goes.
#[derive(Clone)]
struct Offer {
    found: Arc<Found>,
    /// As the panel lists it.
    list: String,
    out: PathBuf,
    /// The folder that was tried before, and why nothing can be saved there.
    refused: Option<String>,
    /// None is left to offer: the user is to choose one. True: the dialog is open.
    choose: Option<bool>,
    /// `out` is the user's choice.
    chosen: bool,
}

/// They are being converted. Dropped before the end it is given up: what is saved by
/// then stays, and nothing half written.
struct Converting {
    shared: Arc<Work>,
    offer: Offer,
    /// As the panel said it when it began.
    to: String,
    began: Instant,
    thread: Option<JoinHandle<()>>,
    _ahead: Ahead,
}

#[derive(Default)]
struct Work {
    /// Other than 0: it stops.
    stop: AtomicI32,
    sum: Mutex<Sum>,
    /// Once it has ended: unfinished files of others that lie in the folder; or why
    /// nothing can be saved there, and none was begun.
    end: Mutex<Option<Result<Vec<PathBuf>, String>>>,
}

/// The folder is made, and takes a file. Err: why not. (Told once, not for each picture.)
fn ready(out: &Path) -> Result<(), String> {
    let was = long_path(out).exists();
    target::make_folder(out)?;
    target::try_folder(out).inspect_err(|_| {
        if !was {
            let _ = std::fs::remove_dir(long_path(out));
        }
    })
}

impl Converting {
    fn start(win: Win, offer: Offer, each: Convert, ext: &'static str, to: String) -> Option<Converting> {
        let shared = Arc::new(Work::default());
        let (theirs, found, out) = (shared.clone(), offer.found.clone(), offer.out.clone());
        let held = memory_now().unwrap_or(0);
        let convert = move || {
            let end = catch_unwind(AssertUnwindSafe(|| {
                ready(&out)?;
                let pictures = &found.pictures;
                let names = Names::new(pictures, &out, ext, IfExists::Rename);
                work(&each, pictures, &names, worker_count(), held, &theirs.stop, &|i, end| {
                    lock(&theirs.sum).add(i, &pictures[i].path, ext, end);
                });
                Ok(names.unfinished)
            }));
            *lock(&theirs.end) = Some(end.unwrap_or_else(|_| Ok(Vec::new())));
            win.post(Msg::Tool);
        };
        let thread = std::thread::Builder::new().name("dfv-batch".into()).spawn(convert).ok()?;
        Some(Converting { shared, offer, to, began: Instant::now(), thread: Some(thread), _ahead: Ahead::new() })
    }

    fn stop(&self) {
        self.shared.stop.store(1, Ordering::Release);
    }

    fn stopped(&self) -> bool {
        console::asked(&self.shared.stop)
    }

    fn all(&self) -> usize {
        self.offer.found.pictures.len()
    }

    /// How many are done with, and of these how many failed.
    fn so_far(&self) -> (usize, usize) {
        let sum = lock(&self.shared.sum);
        (sum.ended, sum.failed.len())
    }

    fn line(&self) -> String {
        let (ended, failed) = self.so_far();
        crate::words::so_far(ended, self.all(), failed)
    }

    fn percent(&self) -> u8 {
        (self.so_far().0 * 100 / self.all().max(1)) as u8
    }
}

impl Drop for Converting {
    fn drop(&mut self) {
        /// Longer than any writer takes to stop and remove what it wrote.
        const LONGEST: Duration = Duration::from_secs(10);
        self.stop();
        let Some(thread) = self.thread.take() else { return };
        let began = Instant::now();
        while !thread.is_finished() && began.elapsed() < LONGEST {
            std::thread::sleep(Duration::from_millis(1));
        }
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
}

#[derive(Default)]
enum Step {
    #[default]
    None,
    Looks(Looking),
    Offers(Offer),
    Converts(Converting),
    /// It is over, and this came of it.
    Over(String),
}

pub struct Converter {
    step: Step,
    /// The status line and its bar, while the panel is closed.
    line: String,
    shown: Progress,
    /// When to look again.
    next: Option<Instant>,
    pressed: Option<Instant>,
    question: Option<Rc<RefCell<Dialog>>>,
    /// The window is to close once it has ended.
    then: Option<Choice>,
    /// What its box's controls stand in.
    host: fn(Tree) -> Host,
    /// The user's Pictures folder, for when nothing can be saved beside them.
    /// (A test says its own.)
    pub pictures: Box<dyn Fn() -> Option<PathBuf>>,
}

impl Converter {
    pub fn new(host: fn(Tree) -> Host) -> Converter {
        Converter { step: Step::None, line: String::new(), shown: Progress::Over, next: None, pressed: None, question: None, then: None, host, pictures: Box::new(|| if cfg!(test) { None } else { os::pictures() }) }
    }

    pub fn converts(&self) -> bool {
        matches!(self.step, Step::Converts(_))
    }

    /// The status line, which has it only while the panel is closed.
    pub fn hint(&self) -> Option<&str> {
        self.converts().then_some(&*self.line).filter(|line| !line.is_empty())
    }

    pub fn due(&self) -> Option<Instant> {
        self.next
    }

    /// What the panel shows of it, with the settings that `model` has now.
    pub fn look(&self, model: &Model) -> Option<Many> {
        Some(match &self.step {
            Step::None => return None,
            Step::Looks(l) => Many { list: crate::words::looking(l.shared.so_far.load(Ordering::Acquire)), ..Many::default() },
            Step::Offers(o) => {
                let n = o.found.pictures.len();
                let (to, button) = if o.choose.is_some() {
                    (String::new(), words::CHOOSE_FOLDER.into())
                } else if n > 0 {
                    (goes(&o.out, model), words::convert_many(n))
                } else {
                    (String::new(), words::OK.into())
                };
                let list = o.refused.iter().chain([&o.list]).map(|s| &**s).collect::<Vec<_>>().join("\n\n");
                Many { list, to, button, percent: None }
            }
            Step::Converts(c) => {
                let button = if c.stopped() { String::new() } else { words::STOP_MANY.into() };
                Many { list: c.line(), to: c.to.clone(), button, percent: Some(c.percent()) }
            }
            Step::Over(list) => Many { list: list.clone(), button: words::OK.into(), ..Many::default() },
        })
    }

    /// These were dropped: they are looked through, and offered.
    pub fn offer(&mut self, files: &[PathBuf], desk: &mut Desk) {
        if self.converts() {
            return desk.say(Some(words::STILL_CONVERTING.into()));
        }
        let files: Vec<PathBuf> = files.iter().map(|f| std::path::absolute(f).unwrap_or_else(|_| f.clone())).collect();
        let Some(first) = files.first() else { return };
        let out = first.parent().unwrap_or(first).join(words::CONVERTED);
        self.step = Looking::start(desk.win, files, out).map_or(Step::None, Step::Looks);
        self.next = Some(desk.now + EVERY);
    }

    /// The one button: convert them, stop that, or put away what came of it.
    pub fn press(&mut self, model: &Model, desk: &mut Desk) {
        if self.pressed.replace(desk.now).is_some_and(|t| desk.now.saturating_duration_since(t) < TWICE) {
            return;
        }
        match std::mem::take(&mut self.step) {
            Step::Offers(offer) if offer.choose.is_some() => {
                let folder = offer.found.pictures.first().and_then(|p| p.path.parent()).unwrap_or(&offer.out).to_path_buf();
                desk.ask(Ask::Folder { title: words::FOLDER_TITLE.into(), folder });
                self.step = Step::Offers(Offer { choose: Some(true), ..offer });
            }
            Step::Offers(offer) if !offer.found.pictures.is_empty() => {
                let to = goes(&offer.out, model);
                self.step = match Converting::start(desk.win, offer, settings(model), model.format.ext, to) {
                    Some(c) => Step::Converts(c),
                    None => Step::Over(crate::words::BROKE.into()),
                };
                self.next = Some(desk.now + EVERY);
            }
            Step::Converts(c) => {
                c.stop();
                self.step = Step::Converts(c);
            }
            Step::Looks(l) => self.step = Step::Looks(l),
            Step::Offers(_) | Step::Over(_) | Step::None => {}
        }
    }

    /// What came of something outside. True: it was this one's, the folder chosen (or none).
    pub fn told(&mut self, told: &Told) -> bool {
        let (Step::Offers(o), Told::Answer(answer)) = (&mut self.step, told) else { return false };
        if o.choose != Some(true) {
            return false;
        }
        o.choose = Some(false);
        if let Answer::File { path, .. } = answer {
            (o.out, o.choose, o.chosen, self.pressed) = (path.clone(), None, true, None);
        }
        true
    }

    /// Esc, with the panel `open` or not. False: there is nothing to give up or put away.
    pub fn escape(&mut self, open: bool) -> bool {
        match &self.step {
            Step::Converts(c) if !c.stopped() => c.stop(),
            Step::Looks(_) | Step::Offers(_) | Step::Over(_) if open => self.put_away(),
            _ => return false,
        }
        true
    }

    /// The panel is closed: what was only offered or told goes with it.
    pub fn hidden(&mut self) {
        if !self.converts() {
            self.put_away();
        }
    }

    fn put_away(&mut self) {
        (self.step, self.next) = (Step::None, None);
    }

    /// `Tool::tick`: what was found, whether it has ended, what the question's answer is.
    /// `open`: the panel is there to say it.
    pub fn tick(&mut self, open: bool, desk: &mut Desk) {
        self.close_or_not(desk);
        let found = match &self.step {
            Step::Looks(l) => lock(&l.shared.end).take(),
            _ => None,
        };
        if let (Some(found), Step::Looks(l)) = (found, &self.step) {
            self.step = Step::Offers(Offer { list: listed(&found), found: Arc::new(found), out: l.out.clone(), refused: None, choose: None, chosen: false });
        }
        let ended = match &self.step {
            Step::Converts(c) => lock(&c.shared.end).take(),
            _ => None,
        };
        match ended {
            Some(Ok(unfinished)) => self.ended(&unfinished, open, desk),
            Some(Err(why)) => self.refused(&why, open, desk),
            None => {}
        }
        let goes_on = matches!(self.step, Step::Looks(_) | Step::Converts(_));
        // (Those that are due, or asked by the way.)
        self.next = self.next.filter(|_| goes_on).map(|t| if t <= desk.now + Duration::from_millis(2) { desk.now + EVERY } else { t });
    }

    fn ended(&mut self, unfinished: &[PathBuf], open: bool, desk: &mut Desk) {
        let Step::Converts(c) = std::mem::take(&mut self.step) else { return };
        let mut sum = std::mem::take(&mut *lock(&c.shared.sum));
        sum.sort();
        let out = c.offer.out.to_string_lossy();
        let mut line = crate::words::saved_many(sum.saved, sum.files, sum.single, &out, sum.bytes, c.began.elapsed().as_secs_f64());
        let failed = sum.failed.len() + c.offer.found.failed.len();
        if failed > 0 {
            line += &words::many_failed(failed);
        }
        if c.stopped() && sum.ended < c.all() {
            line = format!("{} {line}", crate::words::cancelled_many(c.all() - sum.ended));
        }
        let mut list = vec![line.clone()];
        list.extend(sum.failed.iter().map(|(_, said)| said.clone()));
        list.extend(c.offer.found.failed.iter().map(|(path, why)| format!("{}:\n{why}", path.to_string_lossy())));
        list.extend(sum.stopped.iter().chain(&sum.warned).map(|(i, said)| {
            let name = c.offer.found.pictures[*i].path.file_name().unwrap_or_default().to_string_lossy();
            // (How the command line would do it.)
            let said = said.strip_suffix(crate::words::ANOTHER_PAGE).unwrap_or(said);
            format!("{name}:\n{said}")
        }));
        list.extend(sum.losses());
        if !unfinished.is_empty() {
            list.push(crate::words::unfinished(&unfinished.iter().collect::<Vec<_>>()));
        }
        // (The window was to close when they are saved, and some aren't.)
        if failed > 0 && self.then != Some(Choice::Stop) {
            self.unask();
        }
        if let Some(q) = &self.question {
            close::say(&mut q.borrow_mut(), words::MANY_SAVED_MEANWHILE);
        }
        if open {
            self.step = Step::Over(words::first_of(&list, 200));
        } else if failed > 0 && self.then.is_none() {
            tell(words::first_of(&list, 12), desk);
        }
        desk.say(Some(line));
        // (Its thread is over before the window may go.)
        drop(c);
        self.leave(desk);
    }

    /// Nothing can be saved in their folder: they are offered again with another.
    fn refused(&mut self, why: &str, open: bool, desk: &mut Desk) {
        let Step::Converts(c) = std::mem::take(&mut self.step) else { return };
        let mut offer = c.offer.clone();
        // (Its thread is over before the window may go.)
        drop(c);
        let line = crate::words::no_folder(&short_path(&offer.out).to_string_lossy(), why);
        let second = (self.pictures)().map(|p| p.join(words::CONVERTED)).filter(|p| offer.refused.is_none() && *p != offer.out);
        let refused = offer.refused.iter().chain([&line]).cloned().collect::<Vec<_>>().join("\n\n");
        let text = format!("{refused}\n\n{}", words::ANOTHER_FOLDER);
        offer.choose = second.is_none().then_some(false);
        offer.out = second.unwrap_or(offer.out);
        // (Of folders that were chosen the last one is told of, not all.)
        offer.refused = Some(if offer.chosen { line.clone() } else { refused });
        self.step = Step::Offers(offer);
        if self.then != Some(Choice::Stop) {
            self.unask();
        }
        if !open && self.then.is_none() {
            tell(text, desk);
        }
        desk.say(Some(line));
        self.leave(desk);
    }

    /// After every call: the status line and its bar have it while the panel is closed.
    /// `others`: a save or a preview has them.
    pub fn follow(&mut self, open: bool, others: bool, desk: &mut Desk) {
        let (line, progress) = match &self.step {
            // (The panel, or the bar, says how far it is.)
            Step::Converts(c) if self.then == Some(Choice::Finish) => {
                (words::CLOSES_WHEN_CONVERTED.into(), if open { Progress::Over } else { Progress::Percent(c.percent().into()) })
            }
            Step::Converts(c) if !open => (words::converting(&c.line(), c.stopped()), Progress::Percent(c.percent().into())),
            _ => (String::new(), Progress::Over),
        };
        if line != self.line && !others {
            self.line = line;
            if !self.line.is_empty() {
                desk.say(Some(self.line.clone()));
            } else if self.converts() {
                desk.say(None);
            }
        }
        if progress != self.shown && !others {
            self.shown = progress;
            desk.progress(progress);
        }
    }

    // ------------------------------------------------------- the window is closed

    /// `Tool::closing`: while they are converted, only after the user was asked.
    pub fn closing(&mut self, desk: &mut Desk) -> bool {
        if let Some(open) = &self.question {
            let open = open.clone();
            desk.outside(Box::new(move |_| {
                open.borrow().front();
                Told::Done(false)
            }));
            return false;
        }
        let Step::Converts(_) = &self.step else { return true };
        let question = close::ask(words::STILL_CONVERTING, words::STILL_CONVERTING_MORE, self.host);
        let question = Rc::new(RefCell::new(question));
        // (Once the tool has gone nobody wants it.)
        let wanted = Rc::downgrade(&question);
        self.question = Some(question);
        desk.outside(Box::new(move |win| {
            if let Some(question) = wanted.upgrade() {
                if let Told::Window(own) = Dialog::open(&question)(win) {
                    question.borrow_mut().shown(own);
                    win.post(Msg::Tool);
                }
            }
            Told::Done(false)
        }));
        false
    }

    /// The question is answered, if it is.
    fn close_or_not(&mut self, desk: &mut Desk) {
        let Some(button) = self.question.as_ref().and_then(|q| q.borrow().ended()) else { return };
        self.question = None;
        self.then = Some(close::choice(button)).filter(|c| *c != Choice::KeepOpen);
        if let (Some(Choice::Stop), Step::Converts(c)) = (self.then, &self.step) {
            c.stop();
        }
        self.leave(desk);
    }

    /// Not all are saved: the window stays, and the question about it goes.
    fn unask(&mut self) {
        self.then = None;
        if let Some(question) = self.question.take() {
            let question = question.borrow();
            // (Clicked, and its window just about to go: that counts.)
            self.then = question.pressed().map(|b| close::choice(Some(b))).filter(|c| *c == Choice::Stop);
            question.close();
        }
    }

    /// The window closes now if it was to, and nothing goes on any more.
    fn leave(&mut self, desk: &mut Desk) {
        if self.then.is_some() && !self.converts() {
            self.then = None;
            desk.close_window();
        }
    }
}

/// Its question goes with it. (What is converted stops: `Converting`.)
impl Drop for Converter {
    fn drop(&mut self) {
        self.question.iter().for_each(|q| q.borrow().close());
    }
}

/// A box says it: nobody sees the panel.
fn tell(text: String, desk: &mut Desk) {
    let box_ = Ask::Message { title: APP_NAME.into(), text, buttons: Buttons::Ok, error: true };
    desk.outside(Box::new(move |win| {
        os::ask(win, &box_);
        Told::Done(false)
    }));
}

/// What `convert --to` is told with the panel's settings.
fn settings(model: &Model) -> Convert {
    let (quality, lossless) = model.quality(model.format);
    Convert {
        input: Default::default(),
        output: Default::default(),
        format: model.format.key,
        quality: wished(model.format, quality).map(u32::from),
        own_quality: false,
        lossless,
        subsampling: Subsampling::S444,
        size: None,
        fit: None,
        box_: None,
        angle: 0.0,
        ppi: None,
        linear: false,
        colour: if model.srgb { Colour::Srgb } else { Colour::Auto },
        tag: true,
        eight_bits: false,
        page: None,
        raw_preview: false,
        remove: Remove { location: model.no_location, all: model.no_details },
        limits: None,
        trace: false,
        testing: Default::default(),
    }
}

/// Where they go, and how.
fn goes(out: &Path, model: &Model) -> String {
    let (quality, lossless) = model.quality(model.format);
    let quality = Some(quality).filter(|_| model.format.quality != 0);
    words::many_go(&short_path(out).to_string_lossy(), &words::format_as(model.format, quality, lossless), model.cropping)
}

/// What was found, and what was left out of it.
fn listed(found: &Found) -> String {
    let names = found.pictures.iter().map(|p| p.under.join(p.path.file_name().unwrap_or_default()).to_string_lossy().into_owned());
    let mut list = words::names(found.pictures.len(), names);
    for left in Left::ALL {
        let paths: Vec<&PathBuf> = found.left_out.iter().filter(|(_, was)| *was == left).map(|(path, _)| path).collect();
        if !paths.is_empty() {
            list += &format!("\n{}", crate::words::left_out(left, &paths).trim_end());
        }
    }
    let failed: Vec<String> = found.failed.iter().map(|(path, why)| format!("\n{}:\n{why}", path.to_string_lossy())).collect();
    list + &words::first_of(&failed, 5)
}

/// What the tests see of it.
#[cfg(test)]
impl Converter {
    pub fn looks(&self) -> bool {
        matches!(self.step, Step::Looks(_))
    }

    /// How many are done with; None: it is over.
    pub fn so_far(&self) -> Option<usize> {
        if let Step::Converts(c) = &self.step { Some(c.so_far().0) } else { None }
    }

    /// The button was pressed long ago.
    pub fn rested(&mut self) {
        self.pressed = None;
    }

    /// The question when the window is closed.
    pub fn asks(&self) -> Option<Rc<RefCell<Dialog>>> {
        self.question.clone()
    }
}
