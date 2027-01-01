//! The crop tool (C) and "Save as" (Ctrl+S): the box on the picture (`overlay`),
//! the panel beside it (`panel`), saving (`save`) and the preview of an export
//! (`preview`), each made to stand alone, joined as one tool of the window. `batch`
//! converts the pictures that are dropped on it.
//!
//! It is one for both and, once asked for, stays in the window as long as that is
//! there. The crop tool being closed means that it is not to be seen (`open`): it has
//! no panel, no box and no button then and draws nothing, so the window's second
//! buffer is given back. What was set in the panel, a save under way and an open
//! preview outlive that, as in 1.1.0, and "Save as" needs no more of it.
//!
//! Each call goes to the part it is for, and then to `agree`: what the panel's
//! user wished is done there, and each part hears what the others came to.

use std::path::PathBuf;
use std::time::Instant;

use dfv_engine::export::keeps_line;

use super::batch::{several, Converter};
use super::model::offered;
use super::overlay::{Overlay, Place};
use super::panel::{Panel, Wish};
use super::preview::{self, Previewer};
use super::save::{self, Saver};
use super::slot::{Desk, News, Progress, Section, Shown, StandIn, Told, Took, Tool};
use super::words::CROP_HINT;
use crate::json::{float, str as js, Obj};
use crate::viewer::os::{Cursor, Key, Mods, Pointer};
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::ui::access::{Asked, Parts};
use crate::viewer::ui::host::Host;
use crate::viewer::ui::{edit, Control, Id, Tree};
use crate::viewer::words::{Act, CROP_WAITS_FOR_RAW};

pub struct Crop {
    panel: Panel,
    over: Overlay,
    saver: Saver,
    previewer: Previewer,
    many: Converter,
    /// The panel and the box are in the window.
    open: bool,
    /// C was pressed while this RAW file was shown by the JPEG in it: the panel comes
    /// when the picture itself is there.
    waits: Option<PathBuf>,
    /// The panel's bar: that of the save or of the preview, whichever moved last.
    bar: Progress,
    seen: Seen,
}

/// What `agree` came to last.
#[derive(Default)]
struct Seen {
    save: save::State,
    preview: preview::State,
    hint: Option<&'static str>,
    /// Format, quality and lossless, which the options of "Save as" and the
    /// preview's window change too.
    choice: (&'static str, u8, bool),
}

impl Default for Crop {
    fn default() -> Crop {
        Crop::new(Host::new)
    }
}

impl Crop {
    /// With all its controls in hosts of the caller's (the tests' boxes for letters).
    pub fn new(host: fn(Tree) -> Host) -> Crop {
        Crop {
            panel: Panel::new(offered(), host),
            over: Overlay::default(),
            saver: Saver::new(host),
            previewer: Previewer::new(host),
            many: Converter::new(host),
            open: false,
            waits: None,
            bar: Progress::Over,
            seen: Seen::default(),
        }
    }

    /// What it says of itself while nothing is saved or made.
    fn own_hint(&self) -> Option<&'static str> {
        match (&self.waits, &self.over.crop) {
            (Some(_), _) => Some(CROP_WAITS_FOR_RAW),
            (None, crop) => crop.as_ref().map(|_| CROP_HINT),
        }
    }

    fn crop_key(&mut self, desk: &mut Desk) {
        if self.open || self.waits.take().is_some() {
            return self.hide(desk);
        }
        match desk.picture {
            Some(p) if p.stand_in == StandIn::ForNow => {
                self.give_up_waiting(desk);
                self.give_way(desk);
                self.waits = Some(p.header().path.clone());
                desk.say(None);
                desk.real_picture();
            }
            _ => self.show(desk),
        }
    }

    fn show(&mut self, desk: &mut Desk) {
        (self.open, self.waits) = (true, None);
        self.panel.news(News::Picture, desk);
        desk.relayout();
        desk.redraw(desk.shown.canvas);
        desk.say(None);
    }

    /// The panel goes with what is typed in it taken, and the box with it. (A save that
    /// runs and a preview being made go on.)
    fn hide(&mut self, desk: &mut Desk) {
        if self.open {
            self.open = false;
            self.give_up_waiting(desk);
            self.panel.closed();
            self.many.hidden();
            self.over.release();
            self.over.crop = None;
            desk.relayout();
            desk.redraw(desk.shown.canvas);
        }
        desk.say(None);
    }

    /// An export or a preview that was to begin later: there may be no box then.
    fn give_up_waiting(&mut self, desk: &mut Desk) {
        if self.saver.waits() {
            self.saver.escape(desk);
        }
        if self.previewer.waits() {
            self.previewer.cancel(desk);
        }
    }

    /// One thing waits for a RAW file's own picture at a time, what was asked for last:
    /// a waiting "Save as" too, which else needs neither panel nor box.
    fn give_way(&mut self, desk: &mut Desk) {
        if !self.saver.busy() {
            self.saver.escape(desk);
        }
    }

    fn save_as(&mut self, desk: &mut Desk) {
        if desk.picture.is_none() || desk.opening || self.saver.busy() {
            return;
        }
        if self.waits.take().is_some() {
            // (Its line goes before the saver says its own: `agree`.)
            desk.say(None);
            self.seen.hint = self.own_hint();
        }
        self.previewer.cancel(desk);
        if self.open {
            // (What is typed counts.)
            self.panel.take(desk);
            self.obey(desk);
        }
        self.saver.save_as(&self.panel.model, desk);
    }

    /// What was wished in the panel.
    fn obey(&mut self, desk: &mut Desk) {
        for wish in self.panel.wishes() {
            if wish == Wish::Preview {
                self.give_way(desk);
            }
            let (model, crop) = (&self.panel.model, self.over.crop.as_ref());
            match wish {
                Wish::Crop | Wish::Lines => {
                    let (thirds, safe) = (model.thirds, model.trim_line());
                    let crop = (wish == Wish::Crop).then(|| self.panel.now.crop.clone());
                    let ((), parts) = self.over.change(&Place::from(&desk.shown), |o| {
                        if let Some(crop) = crop {
                            o.release();
                            o.crop = crop;
                        }
                        (o.thirds, o.safe) = (thirds, safe);
                    });
                    parts.into_iter().for_each(|p| desk.redraw(p));
                }
                // (What it can't keep of the picture `agree` finds out.)
                Wish::Format => {}
                Wish::Preview => self.previewer.start(model, crop, desk),
                Wish::Export => {
                    self.previewer.cancel(desk);
                    self.saver.export(model, crop, desk);
                }
                Wish::Many => self.many.press(model, desk),
                Wish::Cancel if self.saver.state().busy => self.saver.cancel(desk),
                Wish::Cancel => drop(self.previewer.cancel(desk)),
                Wish::OpenResult => self.saver.open_result(desk),
                Wish::ShowInFolder => self.saver.show_in_folder(desk),
            }
        }
    }

    /// A key that is the window's though the keyboard is in the panel, as 1.1.0 has it:
    /// PgUp and PgDn, and where nothing is typed (as in a list) the letters. An open
    /// list keeps them.
    fn the_windows(&self, key: Key, mods: Mods) -> bool {
        match key {
            _ if mods.ctrl || self.panel.popup() => false,
            Key::PageUp | Key::PageDown => true,
            Key::Char('c' | 'C' | 'f' | 'F' | '0' | '1' | '+' | '-' | '=') => !edit::has_text(&self.panel.host.tree),
            _ => false,
        }
    }

    /// After every call.
    fn agree(&mut self, desk: &mut Desk) {
        self.obey(desk);
        let (save, preview) = (self.saver.state(), self.previewer.state());
        if save.progress != self.seen.save.progress {
            self.bar = save.progress;
        }
        if preview.progress != self.seen.preview.progress && !save.busy {
            self.bar = preview.progress;
        }
        self.over.locked = save.busy;
        if save.busy {
            self.over.release();
        }
        let model = &self.panel.model;
        let (quality, lossless) = model.quality(model.format);
        let choice = (model.format.key, quality, lossless);
        let other = choice != self.seen.choice;
        if other {
            self.previewer.chosen(model);
        }
        let (busy, bar, held) = (save.busy || preview.busy, self.bar, self.over.held());
        // (Another once the picture is loaded: only then it is known of some whether
        // anything of them can be seen through.)
        let loses = desk.picture.filter(|_| self.open).map_or_else(String::new, |p| {
            let lines = [super::pages::saved(p.store, model.format.key), keeps_line(p.header(), model.format, false)];
            lines.into_iter().flatten().collect::<Vec<_>>().join(" ")
        });
        let many = if self.open { self.many.look(model) } else { None };
        let now = &self.panel.now;
        let same = (now.busy, now.progress, now.result, now.held) == (busy, bar, save.result, held) && now.crop == self.over.crop && now.loses == loses && now.many == many;
        if self.open && (other || !same) {
            let crop = self.over.crop.clone();
            self.panel.tell(desk, |now| {
                (now.busy, now.progress, now.result) = (busy, bar, save.result);
                (now.crop, now.held, now.loses, now.many) = (crop, held, loses, many);
            });
        }
        self.many.follow(self.open, save.busy || preview.busy, desk);
        let hint = self.own_hint();
        if hint != self.seen.hint {
            desk.say(None);
        }
        self.seen = Seen { save, preview, hint, choice };
    }

    /// The panel first; what it leaves is the box's.
    fn hand_on(&mut self, desk: &mut Desk, panel: impl FnOnce(&mut Panel, &mut Desk) -> Took, over: impl FnOnce(&mut Overlay, &mut Desk) -> Took) -> Took {
        if !self.open {
            return Took::No;
        }
        let mut took = panel(&mut self.panel, desk);
        self.obey(desk);
        if took == Took::No {
            took = over(&mut self.over, desk);
        }
        self.agree(desk);
        took
    }
}

impl Tool for Crop {
    fn panel(&self) -> Option<f64> {
        self.panel.panel().filter(|_| self.open)
    }

    fn button(&self) -> Option<Act> {
        self.open.then_some(Act::Crop)
    }

    fn act(&mut self, act: Act, desk: &mut Desk) -> Took {
        match act {
            Act::Crop => self.crop_key(desk),
            Act::SaveAs => self.save_as(desk),
            _ => return Took::No,
        }
        self.agree(desk);
        Took::Yes
    }

    fn draws(&self) -> bool {
        self.open
    }

    fn draw(&mut self, buf: &mut BackBuffer, part: Rect, shown: &Shown) {
        self.over.draw_part(&Place::from(shown), buf, part);
        self.panel.draw(buf, part, shown);
    }

    fn rests(&self) -> bool {
        !self.open && !self.saver.busy() && !self.previewer.state().busy
    }

    fn hides_arrows(&self) -> bool {
        self.over.hides_arrows()
    }

    fn popup(&self) -> bool {
        self.panel.popup()
    }

    fn hint(&self) -> Option<&str> {
        self.saver.hint().or(self.previewer.hint()).or(self.many.hint()).or(self.own_hint())
    }

    fn pointer(&mut self, what: Pointer, x: i32, y: i32, mods: Mods, desk: &mut Desk) -> Took {
        // (A drag of the box may go on, and end, over the panel.)
        let held = self.over.held();
        let panel = |p: &mut Panel, d: &mut Desk| if held { Took::No } else { p.pointer(what, x, y, mods, d) };
        self.hand_on(desk, panel, |o, d| o.pointer(what, x, y, mods, d))
    }

    fn cursor(&self, x: i32, y: i32, shown: &Shown) -> Option<Cursor> {
        self.panel.cursor(x, y, shown).or_else(|| Tool::cursor(&self.over, x, y, shown)).filter(|_| self.open)
    }

    fn wheel(&mut self, x: i32, y: i32, delta: i32, mods: Mods, desk: &mut Desk) -> Took {
        self.hand_on(desk, |p, d| p.wheel(x, y, delta, mods, d), |o, d| Tool::wheel(o, x, y, delta, mods, d))
    }

    fn key(&mut self, key: Key, mods: Mods, repeat: bool, desk: &mut Desk) -> Took {
        if desk.in_panel && self.the_windows(key, mods) {
            return Took::No;
        }
        // (What the panel leaves while it has the keyboard is not the box's, and an
        // arrow doesn't move the picture.)
        let arrow = matches!(key, Key::Left | Key::Right | Key::Up | Key::Down);
        let over = |o: &mut Overlay, d: &mut Desk| match (d.in_panel, arrow) {
            (false, _) => Tool::key(o, key, mods, repeat, d),
            (true, true) => Took::Yes,
            (true, false) => Took::No,
        };
        self.hand_on(desk, |p, d| p.key(key, mods, repeat, d), over)
    }

    /// The save, the preview, the pictures dropped, the crop tool: one for each press.
    fn escape(&mut self, desk: &mut Desk) -> Took {
        let took = self.saver.escape(desk) == Took::Yes || self.previewer.escape(desk) == Took::Yes || self.many.escape(self.open);
        if !took && !self.open && self.waits.is_none() {
            return Took::No;
        }
        if !took {
            self.waits = None;
            self.hide(desk);
        }
        self.agree(desk);
        Took::Yes
    }

    /// One picture is opened, as without the panel.
    fn dropped(&mut self, files: &[PathBuf], desk: &mut Desk) -> Took {
        if !self.open || !several(files) {
            return Took::No;
        }
        self.many.offer(files, desk);
        self.panel.host.tree.scroll_to(0);
        self.agree(desk);
        Took::Yes
    }

    fn news(&mut self, news: News, desk: &mut Desk) {
        // (Its first news come before all else: `settings` is what window.ini has, though
        // the panel is never opened.)
        self.panel.begin(desk);
        if self.open {
            self.panel.news(news, desk);
            // (A new picture's box is there before a save of it begins.)
            self.obey(desk);
            self.over.news(news, desk);
            // (There is no box on a RAW file's JPEG.)
            if !desk.opening && desk.picture.is_some_and(|p| p.stand_in == StandIn::ForNow) {
                desk.real_picture();
            }
        }
        if let Some(path) = self.waits.as_ref().filter(|_| matches!(news, News::Picture | News::StandIn)) {
            match desk.picture.filter(|p| p.header().path == *path) {
                Some(p) if p.stand_in == StandIn::ForNow => {}
                Some(_) => self.show(desk),
                None => self.waits = None,
            }
        }
        let (model, crop) = (&self.panel.model, self.over.crop.as_ref());
        self.saver.news(news, model, crop, desk);
        self.previewer.news(news, model, crop, desk);
        self.agree(desk);
    }

    fn tick(&mut self, desk: &mut Desk) {
        if self.open {
            self.panel.tick(desk);
            self.obey(desk);
        }
        self.saver.tick(&mut self.panel.model, desk);
        self.previewer.tick(&mut self.panel.model, self.over.crop.as_ref(), &self.saver, desk);
        self.many.tick(self.open, desk);
        self.agree(desk);
    }

    fn due(&self) -> Option<Instant> {
        self.panel.due().filter(|_| self.open).into_iter().chain(self.many.due()).min()
    }

    fn told(&mut self, told: Told, desk: &mut Desk) {
        // (That is what comes of the preview's own.)
        if self.many.told(&told) {
            self.agree(desk);
        } else if !matches!(told, Told::Done(false)) {
            self.saver.told(told, &mut self.panel.model, desk);
            self.agree(desk);
        }
    }

    fn parts(&self, parts: &mut Parts) {
        if self.open {
            self.panel.parts(parts);
        }
    }

    fn asked(&mut self, id: Id, what: Asked, desk: &mut Desk) {
        let panel = |p: &mut Panel, d: &mut Desk| {
            p.asked(id, what, d);
            Took::Yes
        };
        self.hand_on(desk, panel, |_, _| Took::No);
    }

    fn busy(&self) -> bool {
        self.saver.busy()
    }

    fn closing(&mut self, desk: &mut Desk) -> bool {
        if self.open {
            // (What is typed counts, as the question takes the keyboard.)
            self.panel.take(desk);
        }
        let may = self.saver.closing(desk) && self.many.closing(desk);
        self.agree(desk);
        may
    }

    fn settings(&self) -> Vec<Section> {
        let mut all = self.panel.settings();
        all.push(("preview", self.previewer.settings()));
        all
    }

    fn stands(&self) -> Option<String> {
        let (tree, mut o) = (&self.panel.host.tree, Obj::new());
        let nodes = tree.nodes.iter().filter(|n| self.open && n.shown).map(|n| {
            let (r, mut o) = (tree.scrolled(n.hit), Obj::new());
            let on = match n.control {
                Control::Tick { on } | Control::Radio { on } | Control::Group { on: Some(on) } => on.to_string(),
                _ => "null".into(),
            };
            o.put("id", n.id.to_string()).put("words", js(&n.words)).put("text", js(tree.text(n.id)));
            o.put("on", on).put("enabled", n.enabled.to_string());
            o.put("rect", format!("[{},{},{},{}]", r.x, r.y, r.w, r.h));
            o.line()
        });
        let nodes: Vec<String> = nodes.collect();
        let crop = self.over.crop.as_ref();
        let crop = crop.map(|b| format!("[{}]", [b.cx, b.cy, b.w, b.h, b.angle].map(|v| float(Some(v))).join(",")));
        o.put("open", self.open.to_string())
            .put("waits", self.waits.is_some().to_string())
            .put("saving", self.saver.state().busy.to_string())
            .put("previewing", self.previewer.state().busy.to_string())
            .put("result", self.saver.state().result.to_string())
            .put("box", crop.unwrap_or_else(|| "null".into()))
            .put("controls", format!("[{}]", nodes.join(",")));
        Some(o.line())
    }
}

#[cfg(test)]
mod as_before;
#[cfg(test)]
mod drops;
#[cfg(test)]
mod keeps;
#[cfg(test)]
mod measure;
#[cfg(test)]
mod pages;
#[cfg(test)]
mod reads;
#[cfg(test)]
mod saves;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod walk;
