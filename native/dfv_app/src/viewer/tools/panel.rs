//! The crop and export panel beside the picture (`_build_panel` and what its
//! controls do, deep_field_viewer.py 1466-1797, 2147-2172 and 2289-2575), made of
//! `ui`'s controls and `model`. It knows no engine: what the user wants done
//! outside it are `Wish`es, which whoever owns the panel takes after every call,
//! and what goes on outside it is `Now`, which the owner keeps true (`tell`).
//! The crop box's geometry is done here, on a copy of the one on the picture.
//!
//! Not as 1.1.0, on purpose: while a file is saved, what would change the crop box
//! is off (there the box didn't follow and the controls said something else than
//! it); a read-out without words has no line; and while the box is dragged no line
//! goes away, so that what is below them stays where it is.

use std::ops::RangeInclusive;
use std::sync::{Arc, Weak};

use dfv_engine::colour::profile_name;
use dfv_engine::export::formats::SaveFormat;
use dfv_engine::Store;

use super::batch::Many;
use super::cropbox::CropBox;
use super::model::{offered, Mode, Model};
use super::slot::{Desk, News, Progress, Section, Showing, Shown, StandIn, Took, Tool};
use super::words;
use crate::viewer::arrows::inside;
use crate::viewer::os::{Cursor, Event, Key, Mods, Pointer};
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::ui::access::{Asked, Parts};
use crate::viewer::ui::edit::shown;
use crate::viewer::ui::host::Host;
use crate::viewer::ui::style::Role;
use crate::viewer::ui::{focus, Change, Control, Id, Node, Tree};

/// The panel's width at 96 dpi.
pub const WIDTH: f64 = 357.0;

/// The controls by their places in `Tree::nodes`, top to bottom. (`*_WORD` is what
/// stands before the control, `*_ROOM` what pushes the next one to the right.)
pub mod id {
    use super::{Id, RangeInclusive};

    macro_rules! ids {
        ($($name:ident)*) => {
            #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
            enum Place { $($name),* }
            $(pub const $name: Id = Place::$name as Id;)*
        };
    }
    ids! {
        MANY MANY_LIST MANY_TO MANY_PROGRESS MANY_GO
        IMAGE PICTURE
        OUTPUT_SIZE RESOLUTION PRINT FREEFORM
        SIZE_WORD SIZE SIZE_ROOM SWAP_PRINT WIDTH_WORD WIDTH HEIGHT_WORD HEIGHT INCHES PPI_WORD PPI
        SCREEN_WORD SCREEN SCREEN_ROOM SWAP_SCREEN ACROSS_WORD ACROSS DOWN_WORD DOWN PIXELS
        SCALE_WORD SCALE OF_THE_BOX
        OUTPUT NOTE
        CROP LARGEST CENTRE ANGLE_WORD ANGLE CLOCKWISE ANGLE_ROOM LEVEL THIRDS SAFE SOURCE
        OUTPUT_FILE FORMAT_WORD FORMAT QUALITY_WORD QUALITY LOSSLESS ABOUT_FORMAT LOSES COLOUR_WORD COLOUR LINEAR ABOUT
        NO_LOCATION NO_DETAILS
        EXPORT PREVIEW EXPORT_NOW CANCEL PROGRESS OPEN_RESULT SHOW_IN_FOLDER
    }

    /// The rows of each mode.
    pub const OF_PRINT: RangeInclusive<Id> = SIZE_WORD..=PPI;
    pub const OF_SCREEN: RangeInclusive<Id> = SCREEN_WORD..=PIXELS;
    pub const OF_FREE: RangeInclusive<Id> = SCALE_WORD..=OF_THE_BOX;
}

/// The fields with the sizes of a print and of a screen, as `Model` has them.
const SIZES: [Id; 4] = [id::WIDTH, id::HEIGHT, id::ACROSS, id::DOWN];

/// What the user wants done that the panel can't do itself. (Values typed before
/// are in `Panel::model` by then.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wish {
    /// The crop box on the picture is to be `now.crop` (None: the crop is off): the
    /// crop was switched, the shape changed, or Largest, Center, Level or an angle
    /// asked for. The trim line's place may be another too. A drag of the box that
    /// was there is over (`now.held` says so already).
    Crop,
    /// Other lines on the box: `model.thirds`, `model.trim_line()`.
    Lines,
    /// Another format is chosen: `now.loses` is about the one before, until its
    /// caller tells it.
    Format,
    Preview,
    Export,
    /// The button under the pictures that were dropped (`Now::many`).
    Many,
    /// Give up the save or the preview that is under way.
    Cancel,
    OpenResult,
    ShowInFolder,
}

/// What goes on outside the panel.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Now {
    /// The picture on the screen (`Panel::picture` puts it here).
    pub picture: Option<Picture>,
    /// The crop box as it is; None: there is none.
    pub crop: Option<CropBox>,
    /// The box is being dragged.
    pub held: bool,
    /// No save and no preview can begin: another picture is being opened.
    pub waits: bool,
    /// A RAW file is shown by its JPEG for now: its size is not known yet, and there is
    /// no box. (Export and Preview ask for the picture itself, and wait for it.)
    pub soon: bool,
    /// A save is under way, or a preview is being made.
    pub busy: bool,
    /// The bar's, also when it is over: 100 stands until the next picture.
    pub progress: Progress,
    /// A file was saved from this picture: it can be opened and shown.
    pub result: bool,
    /// What the format can't keep of this picture (6.2); empty: nothing is lost.
    pub loses: String,
    /// Several pictures were dropped, and are to be converted.
    pub many: Option<Many>,
}

/// What the panel says of the picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub name: String,
    pub size: (u32, u32),
    /// Bits a sample in its file.
    pub bits: u8,
    /// Its colour profile's name; None: it has none.
    pub profile: Option<String>,
    pub shown_as_srgb: bool,
}

impl Picture {
    pub fn of(showing: &Showing) -> Picture {
        let h = showing.header();
        Picture {
            name: h.path.file_name().unwrap_or(h.path.as_os_str()).to_string_lossy().into_owned(),
            size: (h.width, h.height),
            bits: h.bits,
            // (As the status line calls one whose name the engine can't tell.)
            profile: profile_name(h.icc.as_deref()).unwrap_or_else(|_| Some("colour profile".into())),
            shown_as_srgb: showing.colour.is_some(),
        }
    }
}

pub struct Panel {
    pub model: Model,
    pub host: Host,
    pub now: Now,
    formats: Vec<&'static SaveFormat>,
    wishes: Vec<Wish>,
    /// Which of the sizes (as in `SIZES`) were set by a list, "Swap" or a new picture
    /// since they counted last. (By a list also to what they were.)
    set: [bool; 4],
    /// Whether linear light would do anything, as it was when that was known last.
    shrinks: bool,
    /// Whether "Remove location" and "Remove all details" are shown: when the
    /// engine can do it (6.4). (Not beside 1.1.0's panel, which has neither.)
    details: bool,
    /// Its lines of window.ini have been read.
    begun: bool,
    /// The button went down on the panel and is still held.
    pressed: bool,
    /// The Tab key was pressed on the picture: if the keyboard comes, it is by that.
    tab: bool,
    /// The picture that `now` is about, to know it again.
    of: Weak<Store>,
    /// `closed`, and not heard of any picture since.
    closed: bool,
}

impl Default for Panel {
    fn default() -> Panel {
        Panel::new(offered(), Host::new)
    }
}

impl Panel {
    /// With these formats in the list, its controls in a host of the caller's.
    pub fn new(formats: Vec<&'static SaveFormat>, host: impl FnOnce(Tree) -> Host) -> Panel {
        let mut panel = Panel {
            model: Model::default(),
            host: host(Tree { nodes: controls(&formats), ..Tree::default() }),
            now: Now::default(),
            formats,
            wishes: Vec::new(),
            set: [false; 4],
            shrinks: true,
            details: dfv_engine::meta::READY,
            begun: false,
            pressed: false,
            tab: false,
            of: Weak::new(),
            closed: false,
        };
        panel.follow();
        panel.set = [false; 4];
        panel
    }

    /// Its lines of window.ini are read, once: at its first `news`, or before the model
    /// is used without the panel.
    pub fn begin(&mut self, desk: &Desk) {
        if !std::mem::replace(&mut self.begun, true) {
            desk.settings("export").iter().for_each(|(name, value)| self.model.restore(name, value));
        }
    }

    // ------------------------------------------------------------- what it is told

    /// Something is another outside: `change` puts it into `Now`, and the controls
    /// say so.
    pub fn tell(&mut self, desk: &mut Desk, change: impl FnOnce(&mut Now)) {
        change(&mut self.now);
        self.follow();
        self.redraw(desk);
    }

    /// Another picture is on the screen, or none. What the panel said of the one
    /// before is gone, but for a save that is still under way. (`News::Picture`
    /// does this.)
    pub fn picture(&mut self, picture: Option<Picture>, desk: &mut Desk) {
        self.take(desk);
        let name = |p: &Option<Picture>| p.as_ref().map(|p| p.name.clone());
        if name(&picture) != name(&self.now.picture) {
            // (Not when a RAW file's own picture takes the place of the JPEG in it.)
            self.host.close_list();
        }
        let Now { waits, soon, busy, progress, .. } = self.now;
        let many = self.now.many.take();
        let progress = if busy { progress } else { Progress::default() };
        self.now = Now { picture, waits, soon, busy, progress, many, ..Now::default() };
        self.new_box(desk);
    }

    /// The tool closes, and the panel is kept for the next time (for the tool's
    /// `Drop`, so without a desk): what is typed counts, nothing has the keyboard, is
    /// held or open any more, and there is no box. What else ends with the tool, a save
    /// given up, is put into `now` before this. The first `News::Picture` after it makes
    /// a new box, and while the picture is still the same the last result stays.
    pub fn closed(&mut self) {
        let field = self.size_field();
        let changes = self.host.closed();
        let changes = self.finished(field, false, changes);
        self.act_on(&changes);
        (self.now.crop, self.now.held) = (None, false);
        // (What was asked for on the way needs a box.)
        self.wishes.clear();
        (self.pressed, self.tab, self.closed) = (false, false, true);
    }

    /// A fresh box for the picture that is there, as large as it can be, unless the
    /// crop is off.
    fn new_box(&mut self, desk: &mut Desk) {
        self.largest_box();
        self.follow();
        self.redraw(desk);
    }

    fn largest_box(&mut self) {
        self.now.crop = self.now.picture.as_ref().filter(|_| !self.now.soon).and_then(|p| self.model.new_box(p.size));
        self.another_box();
    }

    fn another_box(&mut self) {
        self.now.held = false;
        self.wish(Wish::Crop);
    }

    /// What is typed counts now, and the keyboard stays: before anything that uses
    /// the values without a click or Tab in the panel (Ctrl+S on the picture).
    pub fn take(&mut self, desk: &mut Desk) {
        let changes = self.host.take();
        self.heard(changes, desk);
    }

    /// What the user has asked for since this was called last, in that order.
    pub fn wishes(&mut self) -> Vec<Wish> {
        std::mem::take(&mut self.wishes)
    }

    // --------------------------------------------------------- what the controls do

    fn wish(&mut self, wish: Wish) {
        if !self.wishes.contains(&wish) {
            self.wishes.push(wish);
        }
    }

    /// Hand the event to the controls. False: it is nothing to them.
    fn hear(&mut self, event: Event, desk: &mut Desk) -> bool {
        let field = self.size_field();
        // What is typed counts before a click or the wheel elsewhere does anything:
        // it can make another item of a list the current one. (Nothing moves yet, or
        // the pointer would be on something else.)
        let tree = &self.host.tree;
        let at = match event {
            Event::Pointer { what: Pointer::Press, x, y, .. } | Event::Wheel { x, y, .. } => Some(focus::at(tree, x, y)),
            Event::Asked { id, what } if what != Asked::Show => Some(Some(id)),
            _ => None,
        };
        if let Some(at) = at {
            if tree.list.is_none() && at != tree.focus {
                let left = field.filter(|_| self.takes_keyboard(at, matches!(event, Event::Wheel { .. })));
                let changes = self.host.take();
                let changes = self.finished(left, false, changes);
                self.act_on(&changes);
            }
        }
        let enter = matches!(event, Event::Key { key: Key::Enter, .. });
        let changes = self.host.hear(event, desk.now, desk.win);
        let taken = changes.is_some();
        let field = field.filter(|_| enter || self.host.tree.focus != field);
        let changes = self.finished(field, enter, changes.unwrap_or_default());
        self.heard(changes, desk);
        taken
    }

    /// Whether a click on control `at`, or the wheel over it, brings the keyboard there.
    fn takes_keyboard(&self, at: Option<Id>, wheel: bool) -> bool {
        let tree = &self.host.tree;
        let i = at.and_then(|id| tree.index(id)).filter(|&i| tree.nodes[i].acts() && tree.usable(i));
        i.is_some_and(|i| !wheel || matches!(tree.nodes[i].control, Control::Combo { .. } | Control::Number { .. }))
    }

    /// The width or height the keyboard is in.
    fn size_field(&self) -> Option<Id> {
        self.host.tree.focus.filter(|id| SIZES.contains(id))
    }

    /// `changes`, when the size in `field` was left, or Enter pressed there. As in Qt
    /// it counts then also when nobody typed in it, if a list, "Swap" or a new
    /// picture set it since it counted last (to what it was, too), and after Enter
    /// always: the shape again, and its name in the list after "Custom" was picked.
    fn finished(&self, field: Option<Id>, enter: bool, mut changes: Vec<Change>) -> Vec<Change> {
        let Some(typed) = field.map(Change::Typed).filter(|typed| !changes.contains(typed)) else { return changes };
        let k = SIZES.iter().position(|&id| Some(id) == field);
        if enter || k.is_some_and(|k| self.set[k]) {
            changes.insert(0, typed);
        }
        changes
    }

    fn heard(&mut self, changes: Vec<Change>, desk: &mut Desk) {
        self.act_on(&changes);
        self.redraw(desk);
    }

    fn act_on(&mut self, changes: &[Change]) {
        changes.iter().for_each(|&change| self.act(change));
        if changes.iter().any(|c| *c != Change::Look) {
            self.follow();
        }
    }

    fn redraw(&mut self, desk: &mut Desk) {
        self.host.settle();
        self.host.stale().into_iter().for_each(|part| desk.redraw(part));
    }

    /// A control has another value, or was pressed.
    fn act(&mut self, change: Change) {
        if let Change::Typed(id) = change {
            if let Some(k) = SIZES.iter().position(|&s| s == id) {
                self.set[k] = false;
            }
        }
        let m = &mut self.model;
        match change {
            Change::Ticked(id @ (id::RESOLUTION | id::PRINT | id::FREEFORM), true) => {
                m.mode = [Mode::Screen, Mode::Print, Mode::Free][(id - id::RESOLUTION) as usize];
                self.shape();
            }
            // ("Custom" changes nothing: the fields say what it is.)
            Change::Chosen(id::SIZE, k) => {
                m.pick_size(Some(k).filter(|&k| k < words::SIZES.len()));
                if m.size.is_some() {
                    self.set[..2].fill(true);
                    self.shape();
                }
            }
            Change::Chosen(id::SCREEN, k) => {
                m.pick_screen(Some(k).filter(|&k| k < words::SCREENS.len()));
                if m.known_screen.is_some() {
                    self.set[2..].fill(true);
                    self.shape();
                }
            }
            Change::Pressed(id::SWAP_PRINT | id::SWAP_SCREEN) => {
                m.swap();
                self.shape();
            }
            Change::Typed(id @ (id::WIDTH | id::HEIGHT)) => {
                m.print[(id == id::HEIGHT) as usize] = self.host.tree.text(id).into();
                m.size_typed();
                self.shape();
            }
            Change::Typed(id @ (id::ACROSS | id::DOWN)) => {
                m.screen[(id == id::DOWN) as usize] = self.host.tree.text(id).into();
                m.screen_typed();
                self.shape();
            }
            Change::Typed(id::PPI) | Change::Chosen(id::PPI, _) => m.ppi = self.host.tree.text(id::PPI).into(),
            Change::Number(id::SCALE, percent) => m.scale = percent,

            Change::Ticked(id::CROP, on) => {
                m.cropping = on;
                self.largest_box();
            }
            Change::Pressed(id::LARGEST) => self.crop(CropBox::largest),
            Change::Pressed(id::CENTRE) => self.crop(CropBox::centre),
            Change::Pressed(id::LEVEL) => self.crop(|b| b.set_angle(0.0, None)),
            Change::Number(id::ANGLE, angle) => self.crop(|b| b.set_angle(angle, None)),
            Change::Ticked(id::THIRDS, on) => {
                m.thirds = on;
                self.wish(Wish::Lines);
            }
            Change::Ticked(id::SAFE, on) => {
                m.safe = on;
                self.wish(Wish::Lines);
            }

            Change::Chosen(id::FORMAT, k) => {
                m.format = self.formats[k];
                self.wish(Wish::Format);
            }
            Change::Number(id::QUALITY, quality) => {
                let (_, lossless) = m.quality(m.format);
                m.keep_quality(m.format, quality as u8, lossless);
            }
            Change::Ticked(id::LOSSLESS, on) => {
                let (quality, _) = m.quality(m.format);
                m.keep_quality(m.format, quality, on);
            }
            Change::Chosen(id::COLOUR, k) => m.srgb = k == 1,
            Change::Ticked(id::LINEAR, on) => m.linear = on,
            Change::Pressed(id::ABOUT) => self.host.show_tip(id::ABOUT),
            Change::Ticked(id::NO_LOCATION, on) => m.no_location = on,
            Change::Ticked(id::NO_DETAILS, on) => m.no_details = on,

            Change::Pressed(id::MANY_GO) => self.wish(Wish::Many),
            Change::Pressed(id::PREVIEW) => self.wish(Wish::Preview),
            Change::Pressed(id::EXPORT_NOW) => self.wish(Wish::Export),
            Change::Pressed(id::CANCEL) => self.wish(Wish::Cancel),
            Change::Pressed(id::OPEN_RESULT) => self.wish(Wish::OpenResult),
            Change::Pressed(id::SHOW_IN_FOLDER) => self.wish(Wish::ShowInFolder),
            _ => {}
        }
    }

    /// The box takes the shape that the sizes come to.
    fn shape(&mut self) {
        let aspect = self.model.aspect();
        self.crop(|b| b.set_aspect(aspect));
    }

    fn crop(&mut self, change: impl FnOnce(&mut CropBox)) {
        self.now.crop.as_mut().map(change);
        self.another_box();
    }

    // ------------------------------------------------------------- what they show

    /// Every control says what the model and `now` say.
    fn follow(&mut self) {
        let (m, now) = (&self.model, &self.now);
        let mut c = Controls(&mut self.host);
        c.show(id::MANY, now.many.is_some());
        if let Some(many) = &now.many {
            c.0.say(id::MANY_LIST, &many.list, false);
            c.0.say(id::MANY_TO, &many.to, false);
            c.show(id::MANY_PROGRESS, many.percent.is_some());
            c.set(id::MANY_PROGRESS, |n| n.control = Control::Progress { percent: many.percent });
            c.show(id::MANY_GO, !many.button.is_empty());
            c.set(id::MANY_GO, |n| n.words.replace_range(.., &many.button));
        }
        let size = now.picture.as_ref().filter(|_| !now.soon).map(|p| p.size);
        let picture = now.picture.as_ref().map(|p| match size {
            Some(size) => words::picture(&p.name, size, p.bits, p.profile.as_deref(), p.shown_as_srgb),
            None => p.name.clone(),
        });
        c.0.say(id::PICTURE, picture.as_deref().unwrap_or(words::NO_IMAGE), false);

        for (mode, radio, rows) in [
            (Mode::Screen, id::RESOLUTION, id::OF_SCREEN),
            (Mode::Print, id::PRINT, id::OF_PRINT),
            (Mode::Free, id::FREEFORM, id::OF_FREE),
        ] {
            c.tick(radio, m.mode == mode);
            for id in rows.chain([radio]) {
                c.on(id, m.cropping && !now.busy);
                c.show(id, id == radio || m.mode == mode);
            }
        }
        c.choose(id::SIZE, m.size.unwrap_or(words::SIZES.len()));
        c.choose(id::SCREEN, m.known_screen.unwrap_or(words::SCREENS.len()));
        for ((id, set), text) in SIZES.into_iter().zip(&mut self.set).zip(m.print.iter().chain(&m.screen)) {
            *set |= !c.typed(id) && c.0.tree.text(id) != text;
            c.text(id, text);
        }
        c.text(id::PPI, &m.ppi);
        c.number(id::SCALE, m.scale);

        let out = size.map(|size| m.read_out(now.crop.as_ref(), size)).unwrap_or_default();
        c.0.say(id::OUTPUT, &out.size, now.held);
        c.0.say(id::NOTE, &out.note, now.held);
        c.role(id::NOTE, out.colour);
        c.0.say(id::SOURCE, &out.crop, now.held);

        c.tick(id::CROP, m.cropping);
        c.on(id::CROP, !now.busy);
        // (With no box it says what it said last.)
        if let Some(crop) = &now.crop {
            c.number(id::ANGLE, words::degrees(crop.angle));
        }
        c.tick(id::THIRDS, m.thirds);
        c.tick(id::SAFE, m.safe);
        c.on(id::SAFE, m.mode == Mode::Print);

        c.choose(id::FORMAT, self.formats.iter().position(|f| f.key == m.format.key).unwrap_or(usize::MAX));
        let (quality, lossless) = m.quality(m.format);
        for id in [id::QUALITY_WORD, id::QUALITY] {
            c.show(id, m.format.quality != 0);
        }
        c.number(id::QUALITY, quality.into());
        c.on(id::QUALITY, !lossless);
        c.show(id::LOSSLESS, m.format.lossless);
        c.tick(id::LOSSLESS, lossless);
        c.0.say(id::ABOUT_FORMAT, m.format.note, false);
        c.0.say(id::LOSES, &now.loses, false);
        c.choose(id::COLOUR, m.srgb as usize);
        c.tick(id::LINEAR, m.linear);
        // It does something only when the export is smaller than the box. (Where no
        // size can be told, it is as it was.)
        self.shrinks = match (&now.crop, size) {
            (Some(crop), Some(_)) if m.output(crop).is_ok() => m.shrinks(Some(crop)),
            (None, Some(_)) if !m.cropping => false,
            _ => self.shrinks,
        };
        c.on(id::LINEAR, self.shrinks);
        for id in [id::NO_LOCATION, id::NO_DETAILS] {
            c.show(id, self.details);
        }
        c.tick(id::NO_LOCATION, m.no_location || m.no_details);
        c.on(id::NO_LOCATION, !m.no_details);
        c.tick(id::NO_DETAILS, m.no_details);

        let there = now.soon || size.is_some() && (now.crop.is_some() || !m.cropping);
        let ready = there && !now.busy && !now.waits;
        c.on(id::PREVIEW, ready);
        c.on(id::EXPORT_NOW, ready);
        c.on(id::CANCEL, now.busy);
        c.on(id::OPEN_RESULT, now.result);
        c.on(id::SHOW_IN_FOLDER, now.result);
        c.set(id::PROGRESS, |n| {
            n.control = Control::Progress {
                percent: match now.progress {
                    Progress::Over => Some(0),
                    Progress::Unknown => None,
                    Progress::Percent(p) => Some(p.min(100) as u8),
                },
            }
        });
    }
}

/// The controls, to be given what they show. The one that is being typed in keeps
/// its text.
struct Controls<'a>(&'a mut Host);

impl Controls<'_> {
    fn set(&mut self, id: Id, change: impl FnOnce(&mut Node)) {
        if let Some(n) = self.0.tree.nodes.get_mut(id as usize) {
            change(n);
        }
    }

    fn show(&mut self, id: Id, on: bool) {
        self.set(id, |n| n.shown = on);
    }

    fn on(&mut self, id: Id, on: bool) {
        self.set(id, |n| n.enabled = on);
    }

    fn role(&mut self, id: Id, role: Role) {
        self.set(id, |n| n.role = role);
    }

    fn tick(&mut self, id: Id, is: bool) {
        self.set(id, |n| match &mut n.control {
            Control::Tick { on } | Control::Radio { on } | Control::Group { on: Some(on) } => *on = is,
            _ => {}
        });
    }

    fn choose(&mut self, id: Id, k: usize) {
        self.set(id, |n| {
            if let Control::Combo { items, chosen, .. } = &mut n.control {
                *chosen = Some(k).filter(|&k| k < items.len());
            }
        });
    }

    fn typed(&self, id: Id) -> bool {
        self.0.tree.typed && self.0.tree.focus == Some(id)
    }

    fn text(&mut self, id: Id, new: &str) {
        if self.typed(id) {
            return;
        }
        self.set(id, |n| match &mut n.control {
            Control::Field { text, .. } => text.replace_range(.., new),
            Control::Combo { items, chosen, text, .. } => {
                *chosen = items.iter().position(|item| item == new);
                text.replace_range(.., new);
            }
            _ => {}
        });
    }

    /// (Of one that is being typed in the value follows: what is typed counts if it
    /// is another number than that, and gives way to it if it is none.)
    fn number(&mut self, id: Id, new: f64) {
        let typed = self.typed(id);
        self.set(id, |n| {
            if let Control::Number { value, text, decimals, .. } = &mut n.control {
                if *value != new {
                    *value = new;
                    if !typed {
                        *text = shown(new, *decimals);
                    }
                }
            }
        });
    }
}

// ------------------------------------------------------------- how it is built

/// All controls, in 1.1.0's groups and rows.
fn controls(formats: &[&'static SaveFormat]) -> Vec<Node> {
    let mut b = Builder { nodes: Vec::with_capacity(id::SHOW_IN_FOLDER as usize + 1), group: None };
    let label = || Control::Label;
    let radio = || Control::Radio { on: false };
    let tick = || Control::Tick { on: false };
    // (Nine digits: about the 64 pixels of 1.1.0's.)
    let field = || Control::Field { text: String::new(), digits: 9 };
    let list = |items: Vec<String>| Control::Combo { items, chosen: None, text: String::new(), typed: false };
    let with_custom = |items: Vec<String>| list(items.into_iter().chain([words::CUSTOM.into()]).collect());
    let number = |value: f64, min: f64, max: f64, suffix| Control::Number {
        value,
        text: shown(value, 0),
        min,
        max,
        step: 1.0,
        decimals: 0,
        suffix,
        wraps: false,
        live: false,
    };

    b.group(id::MANY, None, words::MANY).shown = false;
    b.line(id::MANY_LIST, label(), "").grow = true;
    b.line(id::MANY_TO, label(), "").grow = true;
    b.line(id::MANY_PROGRESS, Control::Progress { percent: None }, words::MANY).grow = true;
    b.line(id::MANY_GO, Control::Button, "").grow = true;

    b.group(id::IMAGE, None, words::IMAGE);
    b.line(id::PICTURE, label(), "").grow = true;

    b.group(id::OUTPUT_SIZE, None, words::OUTPUT_SIZE);
    b.line(id::RESOLUTION, radio(), words::RESOLUTION).tip = words::RESOLUTION_TIP.into();
    b.beside(id::PRINT, radio(), words::PRINT).tip = words::PRINT_TIP.into();
    b.beside(id::FREEFORM, radio(), words::FREEFORM).tip = words::FREEFORM_TIP.into();
    // A print.
    b.line(id::SIZE_WORD, label(), words::SIZE);
    b.beside(id::SIZE, with_custom(words::SIZES.map(String::from).into()), words::SIZE);
    b.beside(id::SIZE_ROOM, label(), "").grow = true;
    b.beside(id::SWAP_PRINT, Control::Button, words::SWAP);
    b.line(id::WIDTH_WORD, label(), words::WIDTH);
    b.beside(id::WIDTH, field(), words::WIDTH);
    b.beside(id::HEIGHT_WORD, label(), words::HEIGHT);
    b.beside(id::HEIGHT, field(), words::HEIGHT);
    b.beside(id::INCHES, label(), words::INCHES);
    b.line(id::PPI_WORD, label(), words::PPI);
    let ppi = Control::Combo { items: words::PPI_CHOICES.map(String::from).into(), chosen: None, text: String::new(), typed: true };
    b.beside(id::PPI, ppi, words::PPI).grow = true;
    // A screen.
    b.line(id::SCREEN_WORD, label(), words::SCREEN);
    b.beside(id::SCREEN, with_custom(words::SCREENS.map(words::screen).into()), words::SCREEN);
    b.beside(id::SCREEN_ROOM, label(), "").grow = true;
    b.beside(id::SWAP_SCREEN, Control::Button, words::SWAP);
    b.line(id::ACROSS_WORD, label(), words::WIDTH);
    b.beside(id::ACROSS, field(), words::WIDTH);
    b.beside(id::DOWN_WORD, label(), words::HEIGHT);
    b.beside(id::DOWN, field(), words::HEIGHT);
    b.beside(id::PIXELS, label(), words::PIXELS);
    // Any shape.
    b.line(id::SCALE_WORD, label(), words::SCALE);
    b.beside(id::SCALE, number(100.0, 1.0, 400.0, words::PERCENT), words::SCALE);
    b.beside(id::OF_THE_BOX, label(), words::OF_THE_BOX);
    b.line(id::OUTPUT, label(), "").grow = true;
    b.line(id::NOTE, label(), "").grow = true;

    b.group(id::CROP, Some(false), words::CROP).tip = words::CROP_TIP.into();
    b.line(id::LARGEST, Control::Button, words::LARGEST).grow = true;
    b.beside(id::CENTRE, Control::Button, words::CENTRE).grow = true;
    b.line(id::ANGLE_WORD, label(), words::ANGLE);
    let angle = Control::Number {
        value: 0.0,
        text: shown(0.0, 2),
        min: -180.0,
        max: 180.0,
        step: 0.5,
        decimals: 2,
        suffix: words::DEGREES,
        wraps: true,
        live: false,
    };
    b.beside(id::ANGLE, angle, words::ANGLE);
    b.beside(id::CLOCKWISE, label(), words::CLOCKWISE);
    b.beside(id::ANGLE_ROOM, label(), "").grow = true;
    b.beside(id::LEVEL, Control::Button, words::LEVEL);
    b.line(id::THIRDS, tick(), words::THIRDS);
    b.beside(id::SAFE, tick(), words::SAFE);
    b.line(id::SOURCE, label(), "").grow = true;

    b.group(id::OUTPUT_FILE, None, words::OUTPUT_FILE);
    b.line(id::FORMAT_WORD, label(), words::FORMAT);
    b.beside(id::FORMAT, list(formats.iter().map(|f| f.label.to_string()).collect()), words::FORMAT).grow = true;
    b.line(id::QUALITY_WORD, label(), words::QUALITY);
    let quality = b.beside(id::QUALITY, number(90.0, 1.0, 100.0, ""), words::QUALITY);
    if let Control::Number { live, .. } = &mut quality.control {
        *live = true;
    }
    b.beside(id::LOSSLESS, tick(), words::LOSSLESS);
    let note = b.line(id::ABOUT_FORMAT, label(), "");
    (note.grow, note.role) = (true, Role::Dim);
    let loses = b.line(id::LOSES, label(), "");
    (loses.grow, loses.role) = (true, Role::Warn);
    b.line(id::COLOUR_WORD, label(), words::COLOUR);
    b.beside(id::COLOUR, list(words::COLOURS.map(String::from).into()), words::COLOUR).grow = true;
    b.line(id::LINEAR, tick(), words::LINEAR).tip = words::LINEAR_HELP.into();
    b.beside(id::ABOUT, Control::Button, words::ABOUT).tip = words::LINEAR_HELP.into();
    b.line(id::NO_LOCATION, tick(), words::NO_LOCATION).tip = words::NO_LOCATION_TIP.into();
    b.beside(id::NO_DETAILS, tick(), words::NO_DETAILS).tip = words::NO_DETAILS_TIP.into();

    b.group(id::EXPORT, None, words::EXPORT);
    let preview = b.line(id::PREVIEW, Control::Button, words::PREVIEW_BUTTON);
    (preview.grow, preview.tip) = (true, words::PREVIEW_TIP.into());
    b.beside(id::EXPORT_NOW, Control::Button, words::EXPORT_BUTTON).grow = true;
    b.beside(id::CANCEL, Control::Button, words::CANCEL);
    b.line(id::PROGRESS, Control::Progress { percent: Some(0) }, words::EXPORT).grow = true;
    b.line(id::OPEN_RESULT, Control::Button, words::OPEN_RESULT).grow = true;
    b.beside(id::SHOW_IN_FOLDER, Control::Button, words::SHOW_IN_FOLDER).grow = true;
    b.nodes
}

struct Builder {
    nodes: Vec<Node>,
    group: Option<usize>,
}

impl Builder {
    fn group(&mut self, id: Id, on: Option<bool>, words: &str) -> &mut Node {
        self.group = None;
        let at = self.nodes.len();
        self.line(id, Control::Group { on }, words);
        self.group = Some(at);
        &mut self.nodes[at]
    }

    fn line(&mut self, id: Id, control: Control, words: &str) -> &mut Node {
        let at = self.nodes.len();
        debug_assert_eq!(at, id as usize);
        self.nodes.push(Node { inside: self.group, ..Node::new(id, control, words) });
        &mut self.nodes[at]
    }

    fn beside(&mut self, id: Id, control: Control, words: &str) -> &mut Node {
        let n = self.line(id, control, words);
        n.beside = true;
        n
    }
}

// ------------------------------------------------------------- in the window

impl Tool for Panel {
    fn panel(&self) -> Option<f64> {
        Some(WIDTH)
    }

    fn draw(&mut self, buf: &mut BackBuffer, part: Rect, _: &Shown) {
        self.host.draw(buf, part);
    }

    fn popup(&self) -> bool {
        self.host.tree.list.is_some()
    }

    fn pointer(&mut self, what: Pointer, x: i32, y: i32, mods: Mods, desk: &mut Desk) -> Took {
        self.tab = false;
        if !self.pressed && !inside(desk.shown.panel, x, y) {
            return Took::No;
        }
        self.pressed = match what {
            Pointer::Press | Pointer::DoubleClick => true,
            Pointer::Release => false,
            Pointer::Move => self.pressed,
        };
        self.hear(Event::Pointer { what, x, y, mods }, desk);
        Took::Yes
    }

    fn cursor(&self, x: i32, y: i32, shown: &Shown) -> Option<Cursor> {
        self.host.cursor(x, y).filter(|_| self.pressed || inside(shown.panel, x, y))
    }

    fn wheel(&mut self, x: i32, y: i32, delta: i32, mods: Mods, desk: &mut Desk) -> Took {
        if !self.popup() && !inside(desk.shown.panel, x, y) {
            return Took::No;
        }
        self.tab = false;
        self.hear(Event::Wheel { x, y, delta, mods }, desk);
        if !desk.in_panel && self.host.tree.focus.is_some() {
            // (Over a list or a number it brings the keyboard.)
            desk.focus(true);
        }
        Took::Yes
    }

    fn key(&mut self, key: Key, mods: Mods, repeat: bool, desk: &mut Desk) -> Took {
        let tab = key == Key::Tab && !mods.ctrl;
        self.tab = tab && !desk.in_panel;
        // From the last control on (with Shift: from the first back) to the picture.
        // (Esc is taken by an open list alone.)
        if !desk.in_panel || tab && self.host.at_end(mods.shift) {
            return Took::No;
        }
        if self.hear(Event::Key { key, mods, repeat }, desk) { Took::Yes } else { Took::No }
    }

    fn news(&mut self, news: News, desk: &mut Desk) {
        self.begin(desk);
        self.now.waits = desk.opening;
        let soon = desk.picture.is_some_and(|p| p.stand_in == StandIn::ForNow);
        let stays = std::mem::replace(&mut self.now.soon, soon) && !soon;
        // (Empty while the window is minimised, and before it has its place. Not only
        // at `Layout`: another tool's panel, as wide, may have been here before.)
        if desk.shown.panel.w > 0 {
            self.host.place(desk.shown.panel, desk.shown.dpi);
        }
        match news {
            News::Picture => {
                let of = desk.picture.map_or(Weak::new(), |p| Arc::downgrade(p.store));
                let same = std::mem::replace(&mut self.of, of).ptr_eq(&self.of);
                if std::mem::take(&mut self.closed) && same {
                    self.new_box(desk);
                } else {
                    self.picture(desk.picture.as_ref().map(Picture::of), desk);
                }
            }
            // (The picture itself can't be had: the box is for what is there.)
            News::StandIn if stays => self.new_box(desk),
            News::Opening | News::StandIn => {
                if desk.opening {
                    self.host.close_list();
                }
                self.tell(desk, |_| ());
            }
            News::Elsewhere => {
                self.host.close_list();
                self.redraw(desk);
            }
            News::Layout | News::Dpi => self.redraw(desk),
            News::Left | News::Lost => {
                self.pressed = false;
                self.hear(Event::Left, desk);
            }
            News::Focus { back } if desk.in_panel => {
                // (By a click its press comes next, and says where.)
                if std::mem::take(&mut self.tab) {
                    self.host.enter(back);
                    self.redraw(desk);
                }
            }
            News::Focus { .. } => {
                let field = self.size_field();
                let changes = self.host.leave();
                let changes = self.finished(field, false, changes);
                self.heard(changes, desk);
            }
            _ => {}
        }
    }

    fn tick(&mut self, desk: &mut Desk) {
        self.hear(Event::Tool, desk);
    }

    fn parts(&self, parts: &mut Parts) {
        self.host.parts(parts);
    }

    fn asked(&mut self, id: Id, what: Asked, desk: &mut Desk) {
        self.hear(Event::Asked { id, what }, desk);
        if !desk.in_panel && what != Asked::Show && self.host.tree.focus == Some(id) {
            desk.focus(true);
        }
    }

    fn due(&self) -> Option<std::time::Instant> {
        self.host.due()
    }

    fn settings(&self) -> Vec<Section> {
        vec![("export", self.model.settings())]
    }
}

#[cfg(test)]
pub mod tests;
