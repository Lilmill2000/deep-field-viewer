//! The preview of the export (PHASE6_DESIGN 4.4, deep_field_viewer.py 934-1238,
//! 2576-2691): the file as Export would write it, read back, beside the pixels it
//! was made of, in a window of its own. `make` makes it, `window` shows it, and
//! `Previewer` is what the user goes through between them.
//!
//! A `Previewer` is no tool, as `save::Saver` isn't: whoever has the panel hands it
//! what a tool hears, with the panel's `Model` and crop box (`tests.rs` has the
//! smallest tool around one). What it does outside answers `Told::Done(false)`:
//! nobody needs to hear of it.
//!
//! Not as 1.1.0, on purpose:
//! - The picture on the screen is no longer locked meanwhile. When another one is
//!   asked for, a preview being made is given up.
//! - "Update preview" can be pressed while one is made: the new one replaces it.
//! - On the left are the pixels the file's writer was given. (1.1.0 had them in the
//!   picture's own colours, also where the file is in sRGB, and couldn't compare them.)
//! - A PDF's page and an icon are read out of the finished file. (1.1.0 made a JPEG
//!   and a smaller picture in their place.)
//! - What a file too big to preview whole will take is found with samples from all
//!   over it (`export::piece`), not by its area alone.
//! - The file saved for a preview is gone before the preview is seen.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use dfv_engine::error::{plain_words, Doing, Error};
use dfv_engine::export::formats::SaveFormat;
use dfv_engine::export::Refusal;

use super::cropbox::CropBox;
use super::model::Model;
use super::save::{reason, request, Saver};
use super::slot::{Desk, News, Progress, StandIn, Told, Took};
use super::words;
use crate::viewer::os::{self, Ask, Buttons};
use crate::viewer::ui::host::Host;
use crate::viewer::ui::Tree;
use crate::viewer::words::APP_NAME;

mod make;
mod window;

use make::{End, Making, Order};
use window::{Window, Wish};

/// An export of up to this many pixels is previewed whole; of a bigger one, a
/// piece of `SIDE` x `SIDE` pixels.
pub const MOST: u64 = 16_000_000;
pub const SIDE: u32 = 4000;

/// How much of the viewer's screen its window takes.
const SHARE: f64 = 0.8;

const WAITS_FOR_RAW: &str = "Making the preview once the RAW data is in\u{2026}";

/// The part of an export of `out` pixels that is previewed: its left and top edge,
/// width and height in the export's own pixels, around the picture's point `at`;
/// None: all of it (`preview_region`, deep_field_viewer.py:942). `box_` is the
/// export's: its centre and size in the picture, turned by `angle` degrees.
pub fn region(box_: [f64; 4], angle: f64, out: (u32, u32), at: (f64, f64)) -> Option<(u32, u32, u32, u32)> {
    if out.0 as u64 * out.1 as u64 <= MOST {
        return None;
    }
    let [cx, cy, w, h] = box_;
    let (sin, cos) = angle.to_radians().sin_cos();
    let (dx, dy) = (at.0 - cx, at.1 - cy);
    let along = |share: f64, all: u32| {
        let side = all.min(SIDE);
        let from = (share * all as f64 - side as f64 / 2.0).max(0.0).min((all - side) as f64);
        (from.round_ties_even() as u32, side)
    };
    let (left, wide) = along((dx * cos + dy * sin) / w + 0.5, out.0);
    let (top, high) = along((dy * cos - dx * sin) / h + 0.5, out.1);
    Some((left, top, wide, high))
}

/// What the window can choose, and the panel too.
#[derive(Clone, Copy, Debug)]
pub struct Choice {
    pub format: &'static SaveFormat,
    pub quality: u8,
    pub lossless: bool,
}

impl Choice {
    fn of(model: &Model) -> Choice {
        let (quality, lossless) = model.quality(model.format);
        Choice { format: model.format, quality, lossless }
    }

    /// "JPEG, quality 90".
    pub fn words(&self) -> String {
        match self.format {
            f if self.lossless && f.lossless => format!("{}, lossless", f.name()),
            f if f.quality != 0 => format!("{}, quality {}", f.name(), self.quality),
            f => f.name().into(),
        }
    }
}

/// What the panel shows of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// One is being made: Cancel is on.
    pub busy: bool,
    pub progress: Progress,
}

#[derive(Default)]
enum Step {
    #[default]
    None,
    /// A RAW file is shown by the JPEG in it: it begins when the picture itself is
    /// there.
    Waits(PathBuf),
    /// It begins when the one given up before has ended.
    Next,
    Makes(Making),
}

pub struct Previewer {
    step: Step,
    /// Given up, and still about to end.
    ending: Option<Making>,
    /// The status line while one is made.
    line: String,
    shown: Progress,
    window: Option<Rc<RefCell<Window>>>,
    /// The two views beside each other, not in turn; None: not read yet.
    side: Option<bool>,
    /// A file is being saved: that comes first.
    saving: bool,
    host: fn(Tree) -> Host,
}

impl Default for Previewer {
    fn default() -> Previewer {
        Previewer::new(Host::new)
    }
}

impl Previewer {
    /// With the window's controls in a host of the caller's (the tests' boxes for
    /// letters).
    pub fn new(host: fn(Tree) -> Host) -> Previewer {
        Previewer { step: Step::None, ending: None, line: String::new(), shown: Progress::Over, window: None, side: None, saving: false, host }
    }

    pub fn state(&self) -> State {
        State { busy: matches!(self.step, Step::Next | Step::Makes(_)), progress: self.shown }
    }

    /// One begins later: it is to have a box then.
    pub fn waits(&self) -> bool {
        matches!(self.step, Step::Waits(_) | Step::Next)
    }

    /// `Tool::hint`: the line of a preview isn't written over by "Loaded ...".
    pub fn hint(&self) -> Option<&str> {
        self.state().busy.then_some(&*self.line)
    }

    /// The panel's "Preview", and the window's "Update preview": the export as it
    /// would be now, of the picture on the screen.
    pub fn start(&mut self, model: &Model, crop: Option<&CropBox>, desk: &mut Desk) {
        let Some(picture) = desk.picture.filter(|_| !desk.opening) else { return };
        let h = picture.header();
        if picture.stand_in == StandIn::ForNow {
            self.stop(desk);
            self.step = Step::Waits(h.path.clone());
            desk.say(Some(WAITS_FOR_RAW.into()));
            return desk.real_picture();
        }
        let out = match model.export(crop, (h.width, h.height)) {
            Ok(out) => out,
            Err(why) => return tell(why, desk),
        };
        self.stop(desk);
        self.line = words::previewing(model.format);
        desk.say(Some(self.line.clone()));
        self.window(|w| w.says(Some(&self.line), true));
        self.show(Progress::Unknown, desk);
        if self.ending.is_some() {
            self.step = Step::Next;
            return;
        }
        let req = request(model, crop, &out);
        let all = [h.width as f64 / 2.0, h.height as f64 / 2.0, h.width as f64, h.height as f64];
        let view = desk.shown.view;
        let size = (out.width, out.height);
        let order = Order {
            store: picture.store.clone(),
            frame: picture.frame.clone(),
            colour: picture.colour.cloned(),
            piece: region(req.box_.unwrap_or(all), req.angle, size, (view.cx, view.cy)),
            choice: Choice::of(model),
            req,
            size,
        };
        match Making::start(desk.win, order) {
            Some(making) => self.step = Step::Makes(making),
            None => self.failed(plain_words(&Error::internal("no thread for it"), Doing::Save), desk),
        }
    }

    /// What was to begin later begins now, or the user is told why it can't.
    fn begin(&mut self, model: &Model, crop: Option<&CropBox>, desk: &mut Desk) {
        self.stop(desk);
        desk.say(Some(words::NO_PREVIEW.into()));
        self.start(model, crop, desk);
    }

    /// Give up what is being made, if anything is. It ends by itself.
    fn stop(&mut self, desk: &mut Desk) -> bool {
        let step = std::mem::take(&mut self.step);
        let made = match step {
            Step::None => return false,
            Step::Waits(_) | Step::Next => None,
            Step::Makes(making) => {
                making.cancel();
                Some(making)
            }
        };
        self.ending = made.or(self.ending.take());
        self.show(Progress::Over, desk);
        self.window(|w| w.says(None, false));
        true
    }

    /// The panel's "Cancel", and Esc; and before a save begins. False: nothing was
    /// being made.
    pub fn cancel(&mut self, desk: &mut Desk) -> bool {
        let was = self.stop(desk);
        if was {
            desk.say(Some(words::PREVIEW_CANCELLED.into()));
            self.window(|w| w.says(Some(words::PREVIEW_CANCELLED), false));
        }
        was
    }

    /// `Tool::escape`.
    pub fn escape(&mut self, desk: &mut Desk) -> Took {
        if self.cancel(desk) { Took::Yes } else { Took::No }
    }

    /// `Tool::news`: another picture is asked for, or here.
    pub fn news(&mut self, news: News, model: &Model, crop: Option<&CropBox>, desk: &mut Desk) {
        let same = |path: &PathBuf| desk.picture.is_some_and(|p| p.header().path == *path);
        match (&self.step, news) {
            (Step::Waits(path), News::Picture | News::StandIn) if same(path) => {
                if desk.picture.is_some_and(|p| p.stand_in != StandIn::ForNow) {
                    self.begin(model, crop, desk);
                }
            }
            // (The real picture of a RAW file is asked for like any other.)
            (Step::Waits(_), News::Opening) => {}
            // (The viewer says what comes now.)
            (_, News::Picture | News::Opening) => drop(self.stop(desk)),
            _ => {}
        }
    }

    /// `Tool::tick`: how far it is, whether it has ended, and what was done in the
    /// window. True: the format, the quality or lossless is another there, so the
    /// panel is to show its model anew. While `saver` is at a file no preview is made,
    /// as in 1.1.0; its own `tick` comes first.
    pub fn tick(&mut self, model: &mut Model, crop: Option<&CropBox>, saver: &Saver, desk: &mut Desk) -> bool {
        let saving = saver.state().busy;
        if std::mem::replace(&mut self.saving, saving) != saving {
            if saving {
                // (Given up before by whoever began the save, but for one begun since.)
                self.stop(desk);
            }
            self.window(|w| w.saving(saving));
        }
        let mut changed = false;
        for wish in self.window(|w| w.wishes()).unwrap_or_default() {
            match wish {
                Wish::Format(format) => (model.format, changed) = (format, true),
                Wish::Quality(quality, lossless) => {
                    model.keep_quality(model.format, quality, lossless);
                    changed = true;
                }
                Wish::Update if saver.busy() => {}
                Wish::Update => self.start(model, crop, desk),
                Wish::Cancel => {
                    if !self.cancel(desk) {
                        // (It has ended meanwhile: Esc is the window's.)
                        self.window(|w| w.close());
                    }
                }
                Wish::Gone => {
                    self.side = self.window(|w| w.side);
                    self.window = None;
                    self.cancel(desk);
                }
            }
        }
        if changed {
            self.chosen(model);
        }
        if self.ending.as_ref().is_some_and(|m| m.end().is_some()) {
            self.ending = None;
            if matches!(self.step, Step::Next) {
                self.begin(model, crop, desk);
            }
        }
        if let Step::Makes(making) = &self.step {
            let (end, progress) = (making.end(), making.progress());
            match end {
                None => self.show(progress, desk),
                Some(end) => self.ended(end, model, desk),
            }
        }
        changed
    }

    fn ended(&mut self, end: End, model: &Model, desk: &mut Desk) {
        self.step = Step::None;
        self.show(Progress::Over, desk);
        self.window(|w| w.says(None, false));
        match end {
            Err(Refusal::Cancelled) => desk.say(Some(words::PREVIEW_CANCELLED.into())),
            Err(refusal) => self.failed(reason(&refusal), desk),
            Ok(look) => {
                desk.say(Some(words::preview_ready(&look.choice.words())));
                let side = *self.side.get_or_insert_with(|| side_by_side(&desk.settings("preview")));
                match &self.window {
                    Some(window) => {
                        let mut w = window.borrow_mut();
                        w.sharp = !desk.smooth;
                        w.show(look);
                        drop(w);
                        let window = window.clone();
                        desk.outside(Box::new(move |_| {
                            window.borrow().front();
                            Told::Done(false)
                        }));
                    }
                    None => {
                        let mut window = Window::new(look, side, self.host);
                        window.sharp = !desk.smooth;
                        let window = Rc::new(RefCell::new(window));
                        // (That may wait while a box of the viewer's is up. When the tool
                        // has gone by then, nobody wants the window.)
                        let wanted = Rc::downgrade(&window);
                        self.window = Some(window);
                        desk.outside(Box::new(move |over| {
                            let Some(window) = wanted.upgrade() else { return Told::Done(false) };
                            let share = |room: i32| (room as f64 * SHARE) as i32;
                            let (w, h) = over.screen();
                            let title = format!("Export preview \u{2013} {APP_NAME}");
                            let win = over.second(&title, (share(w), share(h)), window.clone());
                            window.borrow_mut().opened(win, over);
                            Told::Done(false)
                        }));
                    }
                }
                self.chosen(model);
            }
        }
    }

    fn failed(&mut self, why: String, desk: &mut Desk) {
        self.step = Step::None;
        self.show(Progress::Over, desk);
        self.window(|w| w.says(None, false));
        desk.say(Some(words::NO_PREVIEW.into()));
        tell(words::preview_failed(&why), desk);
    }

    /// The panel's format, quality or lossless may be another: the window says so.
    pub fn chosen(&self, model: &Model) {
        self.window(|w| w.chosen(Choice::of(model)));
    }

    fn window<R>(&self, f: impl FnOnce(&mut Window) -> R) -> Option<R> {
        self.window.as_ref().map(|w| f(&mut w.borrow_mut()))
    }

    fn show(&mut self, progress: Progress, desk: &mut Desk) {
        if self.shown != progress {
            self.shown = progress;
            desk.progress(progress);
        }
    }

    /// `[preview]` in window.ini, under 1.1.0's own name.
    pub fn settings(&self) -> Vec<(String, String)> {
        let side = self.window(|w| w.side).or(self.side);
        side.map(|side| ("side".into(), side.to_string())).into_iter().collect()
    }
}

/// Its window goes with it. (What is being made stops, and leaves nothing: `Making`.)
impl Drop for Previewer {
    fn drop(&mut self) {
        self.window(|w| w.close());
    }
}

fn side_by_side(settings: &[(String, String)]) -> bool {
    settings.iter().rfind(|(key, _)| key == "side").is_none_or(|(_, value)| value == "true")
}

/// The user is told of something that went wrong.
fn tell(text: String, desk: &mut Desk) {
    let box_ = Ask::Message { title: APP_NAME.into(), text, buttons: Buttons::Ok, error: true };
    desk.outside(Box::new(move |win| {
        os::ask(win, &box_);
        Told::Done(false)
    }));
}

#[cfg(test)]
mod measure;
#[cfg(test)]
mod tests;
