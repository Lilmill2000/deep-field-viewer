//! Saving a picture that is open (deep_field_viewer.py 2519-2565, 2693-2930), in
//! two halves. `Saving` makes a file, on a thread of its own and by the road of
//! `dfv_app convert` (`export::export`): the same request gives the same bytes.
//! It knows nothing of where the request comes from or what is done with the
//! file. `Saver` is what the user goes through: the questions before it (where
//! to, which options, in place of another file), how far it is, giving it up,
//! how it ended, and the window closed meanwhile.
//!
//! A `Saver` is no tool: whoever has the panel hands it what a tool hears, with
//! the panel's `Model` (`tests.rs` has the smallest tool around one). Of a drive
//! that may sleep or be far away the window's thread asks one thing: whether there
//! is a file of a name that got an ending added, in a folder that the system's
//! dialog has just shown. All else is the save's thread's.
//!
//! Not as 1.1.0, on purpose:
//! - A name typed with another format's ending ("a.jpg" for a PNG) gets the right
//!   one behind it in Export too: a file of the wrong kind can't be opened. If
//!   that makes it the name of a file there is, that is asked about.
//! - The picture's own file is also known by another path (a mapped drive, a link, a
//!   share of this PC).
//! - Every writer can be stopped here, so none is said not to be.
//! - Too little room on the disk is told before the work.
//! - The window closed with "Finish", and the file can't be saved: the window
//!   stays, and says why. If the question about it is still open, that goes.
//! - A quality left as the format has it is no wish: a JPEG goes into a PDF as it
//!   is then, as `convert` does it.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::marker::PhantomData;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dfv_engine::budget::usable_cpus;
use dfv_engine::error::{plain_words, Doing, Error};
use dfv_engine::export::formats::{check_size, format_for_path, SaveFormat};
use dfv_engine::export::target::same_file;
use dfv_engine::export::{self, anim, loses, Colour, NotYet, Refusal, Request, Saved};
use dfv_engine::meta::Remove;
use dfv_engine::paths::{dirname, short_path};
use dfv_engine::{sys, work, Budget, Frame, Store};

use super::close::{self, Choice};
use super::cropbox::CropBox;
use super::dialog::Dialog;
use super::model::{offered, Mode, Model, Output};
use super::slot::{Desk, News, Outside, Progress, StandIn, Told, Took};
use super::{options, pages, words};
use crate::viewer::cache::Cache;
use crate::viewer::folder::READ_EXTS;
use crate::viewer::os::{self, Answer, Ask, Buttons, Filter, Msg, Win};
use crate::viewer::render;
use crate::viewer::ui::host::Host;
use crate::viewer::ui::Tree;
use crate::viewer::words::{APP_NAME, SAVE_AS_WAITS_FOR_RAW};

// ------------------------------------------------------------------ making a file

/// A file to be made: a picture that is open, what is wanted of it, and its name.
#[derive(Clone)]
pub struct Job {
    pub store: Arc<Store>,
    pub frame: Arc<Frame>,
    pub req: Request,
    pub out: PathBuf,
    /// The pictures the viewer has read ahead: if it has the file `out` open for one
    /// of them, that is let go of first.
    pub ahead: Option<&'static Cache>,
}

/// How many bytes can still be written into a folder.
pub type Room = fn(&Path) -> Option<u64>;

/// How it ended. Only `Saved` has made a file, and nothing else is left behind.
#[derive(Debug)]
pub enum End {
    Saved(Saved),
    Refused(Refusal),
    /// Not begun: `out` is the picture's own file.
    Itself,
    /// Not begun: it may take more bytes than the disk has left.
    NoRoom { most: u64, left: u64 },
}

/// A save under way on a thread of its own. Dropped before its end it is given
/// up, and leaves no file.
pub struct Saving {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    _ahead: Ahead,
}

/// While one lives, the window goes before the save, or the load of a picture,
/// which works on every CPU: its thread has the higher priority (the others keep
/// the usual one, or a save would take longer than `convert` on a PC with more to
/// do), and with few CPUs it draws without helpers.
pub(in crate::viewer) struct Ahead {
    alone: bool,
    /// It belongs to the window's thread.
    _here: PhantomData<*const ()>,
}

thread_local! {
    static AHEAD: Cell<u32> = const { Cell::new(0) };
}

impl Ahead {
    /// With so many none is left for a drawing's helpers (`worker_count_for`).
    const FEW: usize = 8;

    pub(super) fn new() -> Ahead {
        Ahead::on(usable_cpus())
    }

    /// For a load that keeps every CPU busy, or one that leaves some for a drawing.
    pub(in crate::viewer) fn of_a_load(all: bool) -> Ahead {
        Ahead::on(usable_cpus().filter(|_| all))
    }

    /// On a PC with so many CPUs.
    fn on(cpus: Option<usize>) -> Ahead {
        let alone = cpus.is_some_and(|n| n <= Ahead::FEW);
        if alone {
            render::alone(true);
        }
        if AHEAD.replace(AHEAD.get() + 1) == 0 {
            os::come_first(true);
        }
        Ahead { alone, _here: PhantomData }
    }
}

impl Drop for Ahead {
    fn drop(&mut self) {
        if self.alone {
            render::alone(false);
        }
        if AHEAD.replace(AHEAD.get() - 1) == 1 {
            os::come_first(false);
        }
    }
}

#[derive(Default)]
struct Shared {
    /// Other than 0: it stops.
    cancel: AtomicI32,
    /// The picture is still being loaded, for the window as well.
    waits: AtomicBool,
    percent: AtomicU32,
    end: Mutex<Option<End>>,
}

impl Saving {
    /// Begin, on the window's thread; None: there is no thread for it. `win` gets a
    /// `Msg::Tool` when there is more to show, and for the end. `room`: look first
    /// whether the disk has enough.
    pub fn start(win: Win, job: Job, room: Option<Room>) -> Option<Saving> {
        let shared = Arc::new(Shared { waits: AtomicBool::new(!job.store.status().done()), ..Shared::default() });
        let theirs = shared.clone();
        let thread = std::thread::Builder::new().name("dfv-save".into()).spawn(move || {
            let end = catch_unwind(AssertUnwindSafe(|| make(win, job, room, &theirs)));
            let end = end.unwrap_or_else(|panic| End::Refused(Refusal::Words(work::panic_error(panic))));
            *lock(&theirs.end) = Some(end);
            win.post(Msg::Tool);
        });
        Some(Saving { shared, thread: Some(thread.ok()?), _ahead: Ahead::new() })
    }

    pub fn cancel(&self) {
        self.shared.cancel.store(1, Ordering::Release);
    }

    pub fn cancelled(&self) -> bool {
        self.shared.cancel.load(Ordering::Acquire) != 0
    }

    /// `Unknown` while the picture is still being loaded.
    pub fn progress(&self) -> Progress {
        match self.shared.waits.load(Ordering::Acquire) {
            true => Progress::Unknown,
            false => Progress::Percent(self.shared.percent.load(Ordering::Acquire)),
        }
    }

    /// How it ended, once it has. (Given once.)
    pub fn end(&self) -> Option<End> {
        lock(&self.shared.end).take()
    }
}

impl Drop for Saving {
    fn drop(&mut self) {
        /// Longer than any writer takes to stop and remove what it wrote.
        const LONGEST: Duration = Duration::from_secs(10);
        self.cancel();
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

pub(super) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// The bar moves no more often than that: each time is a message for the window.
const OFTEN: Duration = Duration::from_millis(30);

fn make(win: Win, job: Job, room: Option<Room>, shared: &Arc<Shared>) -> End {
    let Job { store, frame, mut req, out, ahead } = job;
    match one_file(&out, &store.header().path) {
        Ok(true) => return End::Itself,
        Ok(false) => {}
        Err(e) => return End::Refused(Refusal::Words(e)),
    }
    if let Some(room) = room {
        let most = most(&req, (store.header().width, store.header().height));
        if let Some(left) = room(&dirname(&out)).filter(|&left| left < most) {
            return End::NoRoom { most, left };
        }
    }
    // (Not left to the engine: a cancel there also ends the load, which is the
    // window's.)
    let status = store.status();
    while !status.done() {
        if shared.cancel.load(Ordering::Acquire) != 0 {
            return End::Refused(Refusal::Cancelled);
        }
        status.wait_timeout(Duration::from_millis(20));
    }
    shared.waits.store(false, Ordering::Release);
    let (told, last) = (shared.clone(), Mutex::new(None::<Instant>));
    req.progress = Some(Arc::new(export::Progress::telling(move |share| {
        let percent = (share * 100.0) as u32;
        if told.percent.fetch_max(percent, Ordering::AcqRel) >= percent {
            return;
        }
        let mut last = lock(&last);
        if last.is_none_or(|t| t.elapsed() >= OFTEN) {
            *last = Some(Instant::now());
            win.post(Msg::Tool);
        }
    })));
    // (Till the new file is in its place.)
    let _off = ahead.and_then(|a| a.let_go(&out, &|| shared.cancel.load(Ordering::Acquire) != 0));
    // (One that moves is saved whole, where the format has animation.)
    let saved = match anim::moving(&store, req.fmt.key, &out, Budget::now()) {
        Ok(Some(mut frames)) => anim::export_many(anim::Source::Frames(&store, &mut *frames), &|_| Ok(req.clone()), &out, &shared.cancel),
        Ok(None) => export::export(&store, &frame, &req, &out, &shared.cancel),
        Err(refusal) => Err(refusal),
    };
    match saved {
        Ok(saved) => End::Saved(saved),
        Err(refusal) => End::Refused(refusal),
    }
}

/// Whether both names are one file's, by whatever road (or two names of it: a hard
/// link). Err: there is no memory to look.
fn one_file(a: &Path, b: &Path) -> Result<bool, Error> {
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    let like = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.len(), m.modified().ok()));
    // (A server that doesn't number its files gives them all one number: they are to
    // be alike as well.)
    Ok(real(a).is_some_and(|a| Some(a) == real(b)) || same_file(a, b)? && like(a).zip(like(b)).is_none_or(|(a, b)| a == b))
}

/// The bytes the file may take, a little generously: what is not lossy never
/// takes more than the pixels, a lossy photo seldom half or a quarter of them.
fn most(req: &Request, picture: (u32, u32)) -> u64 {
    let (w, h) = req.out_size.unwrap_or(picture);
    let pixels = w as u64 * h as u64;
    let quality = req.quality.unwrap_or(req.fmt.quality);
    match req.fmt.key {
        // (Squares of no more than 256 pixels a side, and of 1,024, all their sizes.)
        "ico" | "cur" => 400_000,
        "icns" => 5_500_000,
        "gif" | "pgm" => pixels,
        "pfm" => pixels * 12,
        "exr" => pixels * 6,
        "pam" | "dds" | "hdr" => pixels * 4,
        _ if req.fmt.quality == 0 || req.lossless && req.fmt.lossless => pixels * 3,
        _ if quality > 90 => pixels * 3 / 2,
        _ => pixels * 3 / 4,
    }
}

// ------------------------------------------------------------ what the user does

/// Which way a save began.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// The crop box as the panel has it, or without one the whole picture.
    Export,
    /// The whole picture, in a format of its own choice.
    SaveAs,
}

/// A save that is being asked about.
struct Plan {
    kind: Kind,
    job: Job,
    /// The picture's size.
    size: (u32, u32),
    /// A print is said to be one.
    print: bool,
}

impl Plan {
    fn name(&self) -> String {
        name_of(&self.job.out)
    }
}

/// How far a plan is.
#[derive(Default)]
enum Step {
    #[default]
    None,
    /// A RAW file is shown by the JPEG in it: it begins when the picture itself is
    /// there.
    Waits(Kind, PathBuf),
    /// Where to? Then, if a file there is to be replaced; the options.
    Where(Plan),
    Replace(Plan),
    Options(Plan, Rc<RefCell<Dialog>>),
    Saves(Plan, Saving),
    /// Is it to be tried though there may be too little room?
    NoRoom(Plan),
}

/// What `Desk::outside` was asked to do, in that order.
enum Asked {
    /// The user is told something.
    Told,
    /// For the step.
    Step,
    /// The question when the window is closed.
    Question,
}

/// What the panel shows of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// A file is being saved: Export is off and Cancel on.
    pub busy: bool,
    /// 100 stands after a save until the next one or the next picture.
    pub progress: Progress,
    /// There is a file for "Open result" and "Show in folder".
    pub result: bool,
}

pub struct Saver {
    step: Step,
    asked: VecDeque<Asked>,
    /// The status line while it saves.
    line: String,
    shown: Progress,
    /// The file saved last from the picture on the screen.
    result: Option<PathBuf>,
    picture: Option<(PathBuf, u32)>,
    question: Option<Rc<RefCell<Dialog>>>,
    /// The window is to close after the save. (`leave`)
    then: Option<Choice>,
    /// Why another program could not be started, from the thread that tried.
    failed: Arc<Mutex<Option<String>>>,
    /// What its boxes' controls stand in.
    host: fn(Tree) -> Host,
    // For the tests: what "Save as" offers, the room on a disk, and the save.
    formats: fn() -> Vec<&'static SaveFormat>,
    room: Room,
    begin: fn(Win, Job, Option<Room>) -> Option<Saving>,
}

impl Default for Saver {
    fn default() -> Saver {
        Saver::new(Host::new)
    }
}

impl Saver {
    /// With its boxes' controls in a host of the caller's (the tests' boxes for
    /// letters).
    pub fn new(host: fn(Tree) -> Host) -> Saver {
        Saver {
            step: Step::None,
            asked: VecDeque::new(),
            line: String::new(),
            shown: Progress::Over,
            result: None,
            picture: None,
            question: None,
            then: None,
            failed: Arc::default(),
            host,
            formats: offered,
            room: sys::disk_left,
            begin: Saving::start,
        }
    }

    pub fn state(&self) -> State {
        State { busy: matches!(self.step, Step::Saves(..)), progress: self.shown, result: self.result.is_some() }
    }

    /// `Tool::busy`: something is asked about, or being saved.
    pub fn busy(&self) -> bool {
        !matches!(self.step, Step::None | Step::Waits(..))
    }

    /// An Export begins when a RAW file's own picture is there: it is to have a box then.
    pub fn waits(&self) -> bool {
        matches!(self.step, Step::Waits(Kind::Export, _))
    }

    /// `Tool::hint`: the line of a save isn't written over by "Loaded ...".
    pub fn hint(&self) -> Option<&str> {
        matches!(self.step, Step::Saves(..)).then_some(&*self.line)
    }

    // ------------------------------------------------------------- beginning

    /// The panel's "Export": the crop box at the size chosen, or without one the
    /// whole picture, in the panel's format, quality and colour.
    pub fn export(&mut self, model: &Model, crop: Option<&CropBox>, desk: &mut Desk) {
        let Some(mut plan) = self.plan(Kind::Export, model.format, desk) else { return };
        let out = match model.export(crop, plan.size) {
            Ok(out) => out,
            Err(why) => return self.refuse(why, desk),
        };
        plan.job.req = request(model, crop, &out);
        plan.print = crop.is_some() && model.mode == Mode::Print;
        let name = format!("{}{}", model.name(&pages::name(&plan.job.store), crop, &out), model.format.ext);
        self.where_to(plan, words::EXPORT_TITLE, name, vec![model.format], 0, desk);
    }

    /// "Save as": the whole picture, every pixel, in another format.
    pub fn save_as(&mut self, model: &Model, desk: &mut Desk) {
        let Some(plan) = self.plan(Kind::SaveAs, model.save_as, desk) else { return };
        let formats = (self.formats)();
        let chosen = formats.iter().position(|f| f.key == model.save_as.key).unwrap_or(0);
        let stem = pages::name(&plan.job.store).file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let name = stem + formats[chosen].ext;
        self.where_to(plan, words::SAVE_AS_TITLE, name, formats, chosen, desk);
    }

    /// The picture on the screen, if a save of it can begin now.
    fn plan(&mut self, kind: Kind, format: &'static SaveFormat, desk: &mut Desk) -> Option<Plan> {
        let picture = desk.picture.filter(|_| !desk.opening && !self.busy())?;
        let h = picture.header();
        if picture.stand_in == StandIn::ForNow {
            self.step = Step::Waits(kind, h.path.clone());
            desk.say(Some(waits_for_raw(kind).into()));
            desk.real_picture();
            return None;
        }
        self.step = Step::None;
        let job = Job { store: picture.store.clone(), frame: picture.frame.clone(), req: Request::new(format), out: PathBuf::new(), ahead: desk.ahead };
        Some(Plan { kind, job, size: (h.width, h.height), print: false })
    }

    /// `News::Picture` and `News::StandIn`: what waited for a RAW file's own
    /// picture begins, or is off when it is another file's.
    pub fn news(&mut self, news: News, model: &Model, crop: Option<&CropBox>, desk: &mut Desk) {
        if !matches!(news, News::Picture | News::StandIn) {
            return;
        }
        let now = desk.picture.map(|p| (p.header().path.clone(), p.header().asked.page));
        if now != self.picture {
            self.picture = now;
            self.result = None;
            self.shown = if self.state().busy { self.shown } else { Progress::Over };
        }
        let Step::Waits(kind, path) = &self.step else { return };
        match desk.picture {
            Some(p) if p.header().path == *path => match (p.stand_in, kind) {
                (StandIn::ForNow, _) => {}
                (_, Kind::Export) => self.export(model, crop, desk),
                (_, Kind::SaveAs) => self.save_as(model, desk),
            },
            _ => self.step = Step::None,
        }
    }

    // --------------------------------------------------------------- the questions

    fn where_to(&mut self, plan: Plan, title: &str, name: String, formats: Vec<&'static SaveFormat>, chosen: usize, desk: &mut Desk) {
        let folder = dirname(&whole(&plan.job.store.header().path));
        let filters = formats.iter().map(|f| Filter { label: words::filter(f), patterns: vec![format!("*{}", f.ext)] });
        let which = Ask::Save { title: title.into(), start: folder.join(name), filters: filters.collect(), chosen };
        self.ask(which, Step::Where(plan), desk);
    }

    /// The answer to it leads on from `step`.
    fn ask(&mut self, question: Ask, step: Step, desk: &mut Desk) {
        self.outside(Box::new(move |win| Told::Answer(os::ask(win, &question))), Asked::Step, desk);
        self.step = step;
    }

    fn outside(&mut self, job: Outside, what: Asked, desk: &mut Desk) {
        desk.outside(job);
        self.asked.push_back(what);
    }

    /// The user is told of something that went wrong.
    fn tell(&mut self, text: String, desk: &mut Desk) {
        let box_ = Ask::Message { title: APP_NAME.into(), text, buttons: Buttons::Ok, error: true };
        self.outside(Box::new(move |win| Told::Answer(os::ask(win, &box_))), Asked::Told, desk);
    }

    /// Nothing comes of it.
    fn refuse(&mut self, why: String, desk: &mut Desk) {
        self.step = Step::None;
        self.stay();
        self.tell(why, desk);
    }

    /// `Tool::told`.
    pub fn told(&mut self, told: Told, model: &mut Model, desk: &mut Desk) {
        match (self.asked.pop_front(), told) {
            (Some(Asked::Step), told) => match (std::mem::take(&mut self.step), told) {
                (Step::Where(plan), Told::Answer(Answer::File { path, filter })) => self.answered(plan, path, filter, model, desk),
                (Step::Replace(plan), Told::Answer(Answer::Yes)) => self.options(plan, model, desk),
                (Step::NoRoom(plan), Told::Answer(Answer::Yes)) if self.then != Some(Choice::Stop) => self.start(plan, None, desk),
                (Step::NoRoom(_), _) => {
                    self.stay();
                    desk.say(Some(words::CANCELLED.into()));
                }
                (Step::Options(plan, dialog), Told::Window(win)) => {
                    dialog.borrow_mut().shown(win);
                    self.step = Step::Options(plan, dialog);
                    self.chosen(model, desk);
                }
                // (Given up.)
                _ => {}
            },
            (Some(Asked::Question), Told::Window(win)) => match &self.question {
                Some(q) => {
                    q.borrow_mut().shown(win);
                    self.close_or_not(desk);
                }
                // (`unask`)
                None => win.iter().for_each(|w| w.close()),
            },
            _ => {}
        }
        self.leave(desk);
    }

    /// Where the user wants it. A format's own ending decides it in "Save as"; what
    /// is typed otherwise gets the one of the format chosen.
    fn answered(&mut self, mut plan: Plan, mut out: PathBuf, filter: usize, model: &mut Model, desk: &mut Desk) {
        let (typed, formats) = (format_for_path(&out), (self.formats)());
        let format = match (plan.kind, typed) {
            (Kind::Export, _) => plan.job.req.fmt,
            (Kind::SaveAs, Some(format)) if formats.iter().any(|f| f.key == format.key) => format,
            (Kind::SaveAs, _) => formats.get(filter).copied().unwrap_or(plan.job.req.fmt),
        };
        let added = typed.is_none_or(|f| f.key != format.key);
        if added {
            out.as_mut_os_string().push(format.ext);
        }
        plan.job.req.fmt = format;
        plan.job.out = out;
        if same(&plan.job.out, &plan.job.store.header().path) {
            return self.refuse(words::OVERWRITE.into(), desk);
        }
        if added && std::fs::symlink_metadata(&plan.job.out).is_ok() {
            // (The system's dialog has asked about the name as it was typed.)
            let text = words::replace(&plan.name());
            return self.ask(yes_or_no(text), Step::Replace(plan), desk);
        }
        self.options(plan, model, desk);
    }

    /// In "Save as" a format with a quality is asked about.
    fn options(&mut self, plan: Plan, model: &mut Model, desk: &mut Desk) {
        if plan.kind == Kind::Export {
            return self.start(plan, Some(self.room), desk);
        }
        let format = plan.job.req.fmt;
        if let Err(e) = check_size(format, plan.size.0.into(), plan.size.1.into(), None) {
            return self.refuse(plain_words(&e, Doing::Save), desk);
        }
        if format.quality == 0 {
            model.save_as = format;
            return self.start(plan, Some(self.room), desk);
        }
        let mut summary = words::options(&plan.name(), plan.size, &loses(plan.job.store.header(), format, plan.job.req.eight_bits));
        if let Some(which) = super::pages::saved(&plan.job.store, format.key) {
            summary.push('\n');
            summary.push_str(&which);
        }
        let dialog = options::dialog(format, &summary, model.quality(format), self.host);
        let dialog = Rc::new(RefCell::new(dialog));
        self.outside(Dialog::open(&dialog), Asked::Step, desk);
        self.step = Step::Options(plan, dialog);
    }

    /// The options are chosen, if they are.
    fn chosen(&mut self, model: &mut Model, desk: &mut Desk) {
        let ended = match &self.step {
            Step::Options(_, dialog) => dialog.borrow().ended(),
            _ => None,
        };
        let Some(button) = ended else { return };
        let Step::Options(mut plan, dialog) = std::mem::take(&mut self.step) else { return };
        // (No button: there could be no box. It goes on with what was offered.)
        if button.is_some_and(|b| b != options::id::SAVE) {
            return;
        }
        let (quality, lossless) = options::chosen(dialog.borrow().tree());
        let format = plan.job.req.fmt;
        // (A lossy WebP holds fewer pixels than a lossless one.)
        if let Err(e) = check_size(format, plan.size.0.into(), plan.size.1.into(), Some(lossless)) {
            return self.refuse(plain_words(&e, Doing::Save), desk);
        }
        model.keep_quality(format, quality, lossless);
        (plan.job.req.quality, plan.job.req.lossless) = (wished(format, quality), lossless);
        model.save_as = format;
        self.start(plan, Some(self.room), desk);
    }

    // --------------------------------------------------------------- the save itself

    fn start(&mut self, plan: Plan, room: Option<Room>, desk: &mut Desk) {
        let Some(saving) = (self.begin)(desk.win, plan.job.clone(), room) else {
            let why = plain_words(&Error::internal("no thread for it"), Doing::Save);
            return self.refuse(words::save_failed(&plan.name(), &why), desk);
        };
        self.say(words::saving(&plan.name(), &stopped(plan.job.req.fmt)), desk);
        self.show(saving.progress(), desk);
        self.step = Step::Saves(plan, saving);
    }

    fn say(&mut self, line: String, desk: &mut Desk) {
        self.line.clone_from(&line);
        desk.say(Some(line));
    }

    fn show(&mut self, progress: Progress, desk: &mut Desk) {
        if self.shown != progress {
            self.shown = progress;
            desk.progress(progress);
        }
    }

    /// `Tool::tick`: how far it is, whether it has ended, what a box said.
    pub fn tick(&mut self, model: &mut Model, desk: &mut Desk) {
        self.chosen(model, desk);
        self.close_or_not(desk);
        if let Step::Saves(_, saving) = &self.step {
            let (end, progress) = (saving.end(), saving.progress());
            match end {
                Some(end) => self.ended(end, desk),
                None => self.show(progress, desk),
            }
        }
        let failed = lock(&self.failed).take();
        if let Some(why) = failed {
            self.tell(why, desk);
        }
    }

    fn ended(&mut self, end: End, desk: &mut Desk) {
        let Step::Saves(plan, _) = std::mem::take(&mut self.step) else { return };
        let name = plan.name();
        self.show(Progress::Over, desk);
        if !matches!(end, End::Saved(_)) {
            self.unask();
        }
        match end {
            End::Saved(saved) => {
                let several = match saved.pictures {
                    1 => super::pages::one_saved(&plan.job.store),
                    n => crate::words::with_several(n, true),
                };
                desk.say(Some(words::saved(&name, &saved, plan.print) + &several + &words::left_out(&saved.lost)));
                self.result = Some(whole(&plan.job.out));
                self.shown = Progress::Percent(100);
                self.question.iter().for_each(|q| close::saved(&mut q.borrow_mut(), &name));
            }
            End::Refused(Refusal::Cancelled) => desk.say(Some(words::CANCELLED.into())),
            End::NoRoom { .. } if self.then == Some(Choice::Stop) => desk.say(Some(words::CANCELLED.into())),
            End::NoRoom { most, left } => {
                desk.say(None);
                let text = words::little_room(&name, most, left);
                return self.ask(yes_or_no(text), Step::NoRoom(plan), desk);
            }
            End::Itself => {
                desk.say(None);
                self.tell(words::OVERWRITE.into(), desk);
                self.stay();
            }
            End::Refused(refusal) => {
                desk.say(Some(words::not_saved(&name)));
                self.tell(words::save_failed(&name, &reason(&refusal)), desk);
                self.stay();
            }
        }
        self.leave(desk);
    }

    /// The window was to close when the file is saved, and it isn't.
    fn stay(&mut self) {
        self.then = self.then.filter(|then| *then == Choice::Stop);
    }

    /// Nothing is being saved any more, nor has it been: the question about that goes.
    fn unask(&mut self) {
        let Some(question) = self.question.take() else { return };
        let question = question.borrow();
        // (Clicked, and its window just about to go: that counts.)
        self.then = question.pressed().map(|b| close::choice(Some(b))).or(self.then).filter(|c| *c != Choice::KeepOpen);
        question.close();
    }

    /// The window closes now if it was to after the save, and that has ended. Not
    /// while the user is told or asked something: the system's box hears the
    /// window's messages itself, and nobody closes a window under one. (`told` comes
    /// here again.)
    fn leave(&mut self, desk: &mut Desk) {
        if self.then.is_some() && self.asked.is_empty() && matches!(self.step, Step::None) {
            self.then = None;
            desk.close_window();
        }
    }

    /// The panel's "Cancel", and Esc.
    pub fn cancel(&mut self, desk: &mut Desk) {
        if let Step::Saves(plan, saving) = &self.step {
            if !saving.cancelled() {
                saving.cancel();
                let line = words::cancelling(Some(&stopped(plan.job.req.fmt)));
                self.say(line, desk);
            }
        }
    }

    /// `Tool::escape`.
    pub fn escape(&mut self, desk: &mut Desk) -> Took {
        match self.step {
            Step::Saves(..) => self.cancel(desk),
            Step::Waits(..) => {
                self.step = Step::None;
                desk.say(None);
            }
            _ => return Took::No,
        }
        Took::Yes
    }

    // ------------------------------------------------------- the window is closed

    /// `Tool::closing`: while a file is saved, only after the user was asked.
    pub fn closing(&mut self, desk: &mut Desk) -> bool {
        let open = match (&self.question, &self.step) {
            (Some(question), _) => question.clone(),
            (None, Step::Options(_, options)) => options.clone(),
            (None, Step::Saves(plan, _)) => {
                let question = close::dialog(&plan.name(), &stopped(plan.job.req.fmt), self.host);
                let question = Rc::new(RefCell::new(question));
                self.question = Some(question.clone());
                self.outside(Dialog::open(&question), Asked::Question, desk);
                return false;
            }
            (None, step) => return matches!(step, Step::None | Step::Waits(..)),
        };
        let front = move |_| {
            open.borrow().front();
            Told::Done(true)
        };
        self.outside(Box::new(front), Asked::Told, desk);
        false
    }

    /// The question is answered, if it is.
    fn close_or_not(&mut self, desk: &mut Desk) {
        let Some(button) = self.question.as_ref().and_then(|q| q.borrow().ended()) else { return };
        self.question = None;
        let choice = close::choice(button);
        self.then = Some(choice).filter(|c| *c != Choice::KeepOpen);
        let Step::Saves(plan, saving) = &self.step else {
            // (It has ended meanwhile.)
            return self.leave(desk);
        };
        let (name, format) = (plan.name(), stopped(plan.job.req.fmt));
        let line = match choice {
            _ if saving.cancelled() && choice != Choice::Stop => return,
            Choice::Finish => words::closes_when_saved(&name),
            Choice::Stop => {
                saving.cancel();
                words::closes_when_stopped(&format)
            }
            Choice::KeepOpen => words::saving(&name, &format),
        };
        self.say(line, desk);
    }

    // ------------------------------------------------------------ the finished file

    /// "Open result": in another window of the viewer, or what the viewer can't
    /// read in the program for it.
    pub fn open_result(&mut self, desk: &mut Desk) {
        let Some(path) = self.result.clone() else { return };
        let lower = path.to_string_lossy().to_lowercase();
        let open = if READ_EXTS.iter().any(|ext| lower.ends_with(ext)) { os::open_in_viewer } else { os::open_with_default };
        self.start_other(move || open(&path).map_err(|why| words::cannot_open(&name_of(&path), &why)), desk);
    }

    pub fn show_in_folder(&mut self, desk: &mut Desk) {
        let Some(path) = self.result.clone() else { return };
        self.start_other(move || os::reveal(&path).map_err(|why| words::cannot_show(&path.to_string_lossy(), &why)), desk);
    }

    /// Another program is started, on a thread: that takes a while. `tick` tells
    /// the user if it can't be.
    fn start_other(&self, start: impl FnOnce() -> Result<(), String> + Send + 'static, desk: &Desk) {
        let (failed, win) = (self.failed.clone(), desk.win);
        let _ = std::thread::Builder::new().name("dfv-start".into()).spawn(move || {
            if let Err(why) = start() {
                *lock(&failed) = Some(why);
                win.post(Msg::Tool);
            }
        });
    }
}

/// Its boxes go with it. (A save stops, and leaves nothing: `Saving`.)
impl Drop for Saver {
    fn drop(&mut self) {
        if let Step::Options(_, dialog) = &self.step {
            dialog.borrow().close();
        }
        self.question.iter().for_each(|q| q.borrow().close());
    }
}

/// What the panel's settings ask of the engine: `out` is what `Model::export` said.
pub fn request(model: &Model, crop: Option<&CropBox>, out: &Output) -> Request {
    let (quality, lossless) = model.quality(model.format);
    Request {
        quality: wished(model.format, quality),
        lossless,
        colour: if model.srgb { Colour::Srgb } else { Colour::Auto },
        box_: crop.map(|c| [c.cx, c.cy, c.w, c.h]),
        out_size: crop.map(|_| (out.width, out.height)),
        angle: crop.map_or(0.0, |c| c.angle),
        ppi: out.ppi,
        linear: model.linear && model.shrinks(crop),
        remove: Remove { location: model.no_location, all: model.no_details },
        ..Request::new(model.format)
    }
}

/// A quality other than the format's own.
pub(super) fn wished(format: &SaveFormat, quality: u8) -> Option<u8> {
    Some(quality).filter(|&q| format.quality != 0 && q != format.quality)
}

/// The format as the words are to have it: every writer stops when it is told
/// to (1.1.0's couldn't, some of them; the table is still its).
fn stopped(format: &SaveFormat) -> SaveFormat {
    SaveFormat { can_cancel: true, ..*format }
}

fn waits_for_raw(kind: Kind) -> &'static str {
    match kind {
        Kind::Export => words::EXPORT_WAITS_FOR_RAW,
        Kind::SaveAs => SAVE_AS_WAITS_FOR_RAW,
    }
}

pub(super) fn reason(refusal: &Refusal) -> String {
    match refusal {
        Refusal::Load(e) => plain_words(e, Doing::Read),
        Refusal::Words(e) => plain_words(e, Doing::Save),
        Refusal::NotYet(NotYet::Format(name)) => crate::words::not_yet_format(name),
        Refusal::Cancelled => words::CANCELLED.into(),
    }
}

fn yes_or_no(text: String) -> Ask {
    Ask::Message { title: APP_NAME.into(), text, buttons: Buttons::YesNo, error: false }
}

fn name_of(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

/// From the root on, as people know it.
fn whole(path: &Path) -> PathBuf {
    short_path(&std::path::absolute(path).unwrap_or_else(|_| path.into()))
}

/// Whether the two paths are the same but for how they are written.
fn same(a: &Path, b: &Path) -> bool {
    let (a, b) = (whole(a), whole(b));
    let small = |p: &Path| p.to_string_lossy().to_lowercase();
    a == b || cfg!(any(windows, target_os = "macos")) && small(&a) == small(&b)
}

#[cfg(test)]
mod measure;
#[cfg(test)]
pub(super) mod tests;
