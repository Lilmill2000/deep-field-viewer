//! What the window shows, for a screen reader (`ui::access`), and what one wants done
//! in it. The toolbar, the status bar, the arrows and the full-screen bar are told by
//! their tooltips (`chrome::tip_ids`): a button that has one is here without another
//! word. The tools tell their own (`Tool::parts`).
#![cfg_attr(not(windows), allow(dead_code))] // (R7b's readers ask on Linux and macOS.)

use super::chrome::{self, TIP_BAR, TIP_MSG, TIP_NEXT, TIP_PREV, TIP_WARN};
use super::render::Rect;
use super::tools::slot::Took;
use super::ui::access::{self, Asked, Key, Kind, Parts, PANEL, PICTURE, STATUS, TOOLBAR};
use super::{arrows, base_name, fullscreen, words, App};

/// The full-screen bar.
const FULL_BAR: Key = Key { of: 0, id: 1004, item: 0 };
const PIXEL: u16 = 1010;
const PAGES: u16 = 1011;
const ZOOM: u16 = 1012;
const LOADING: u16 = 1013;

/// The middle of what is clicked.
fn middle(r: Rect) -> (i32, i32) {
    (r.x + r.w / 2, r.y + r.h / 2)
}

impl App {
    pub(super) fn parts(&self) -> Parts {
        let mut parts = Parts::default();
        parts.add(PICTURE.id, Kind::Picture, &self.picture_name(), self.layout.canvas).keyboard = true;
        let panel = self.tools.panel().map(|p| p.0).filter(|_| self.layout.panel.w > 0);
        for o in &self.tools.open {
            if panel == Some(o.id) {
                let button = words::TOOLBAR.iter().find(|t| t.act.is_some() && t.act == o.tool.button());
                let name = button.and_then(|b| b.text).unwrap_or("Panel");
                (parts.of, parts.inside) = (0, None);
                parts.add(PANEL.id, Kind::Panel, name, self.layout.panel);
                parts.inside = Some(PANEL);
            }
            parts.of = o.id;
            let before = parts.list.len();
            o.tool.parts(&mut parts);
            // (Of a tool with nothing of its own to see: it is about the picture.)
            let all = parts.list[before..].iter_mut().filter(|p| p.kind != Kind::Item && p.place == Rect::default());
            all.for_each(|p| p.place = self.layout.canvas);
            (parts.of, parts.inside) = (0, None);
        }
        // What lies on top comes last: a reader that asks what is under the pointer
        // looks from the end. That is the arrows and the full-screen bar over the
        // picture, and the strips over what is scrolled out of the panel.
        self.strip_parts(&mut parts);
        parts.inside = None;
        if self.tools.keys.is_none() || parts.focus.is_none() {
            parts.focus = Some(PICTURE);
        }
        parts
    }

    /// The picture is told by its name, its size and how large it is shown.
    fn picture_name(&self) -> String {
        let Some(p) = &self.picture else { return words::EMPTY_CANVAS.into() };
        let (h, t) = (p.store.header(), &self.chrome.texts);
        let size = format!("{} \u{d7} {} pixels", words::thousands(h.width as u64), words::thousands(h.height as u64));
        let mut name = format!("{}, {size}, shown at {}", base_name(&h.path), words::zoom_label(Some(self.view.zoom)).trim());
        if !t.pages.is_empty() {
            name = format!("{name}, {}", t.pages);
        }
        name
    }

    fn strip_parts(&self, parts: &mut Parts) {
        let (ch, l) = (&self.chrome, &self.layout);
        if !ch.buttons.is_empty() {
            parts.add(TOOLBAR.id, Kind::Bar, "Toolbar", l.toolbar);
        }
        if ch.bar_tips.iter().any(|r| r.w > 0) {
            parts.add(FULL_BAR.id, Kind::Bar, "Full screen bar", self.bar.band());
        }
        if ch.status.msg.w > 0 {
            parts.add(STATUS.id, Kind::Status, "Status", l.status);
            parts.inside = Some(STATUS);
            let (t, s) = (&ch.texts, &ch.status);
            if let (Some(r), Some((name, help))) = (s.warn, (!t.warn.is_empty()).then(|| access::named(&t.warn, if t.chip { words::RAW_CHIP_TIP } else { "" }))) {
                parts.add(TIP_WARN as u16, Kind::News, &name, r).help = help;
            }
            parts.add(TIP_MSG as u16, Kind::News, &t.msg, s.msg);
            if let Some(r) = s.bar.filter(|_| t.bar.visible) {
                access::progress(parts.add(LOADING, Kind::Progress, "Progress", r), (!t.bar.busy).then_some(t.bar.value));
            }
            for (id, before, words, r) in [(PAGES, "", &t.pages, s.pages.unwrap_or_default()), (PIXEL, "", &t.pixel, s.pixel), (ZOOM, "Zoom ", &t.zoom, s.zoom)] {
                if !words.trim().is_empty() {
                    parts.add(id, Kind::Words, &format!("{before}{}", words.trim()), r);
                }
            }
        }
        for id in chrome::tip_ids() {
            let r = chrome::tip_rect(ch, id);
            if matches!(id, TIP_WARN | TIP_MSG) || r.w <= 0 || r.h <= 0 {
                continue;
            }
            // Its place in the toolbar, or in the bar that has the same entries.
            let of_bar = id.checked_sub(TIP_BAR);
            let shown = of_bar.map_or_else(|| words::tool(id - 1).and_then(|t| t.text), fullscreen::entry_shown);
            let tip = chrome::tip_text(ch, id);
            let (tip, keys) = access::keys_of(&tip);
            let (name, help) = access::named(shown.unwrap_or(""), tip);
            let (x, y) = middle(r);
            let within = |bar: Rect| arrows::inside(bar, x, y);
            parts.inside = match id {
                TIP_PREV | TIP_NEXT => None,
                _ if of_bar.is_some() => Some(FULL_BAR),
                _ if within(l.toolbar) => Some(TOOLBAR),
                _ => within(l.status).then_some(STATUS),
            };
            let enabled = match id {
                TIP_PREV | TIP_NEXT => true,
                _ if of_bar.is_some() => self.bar.at(x, y).is_some(),
                _ => ch.button_at(x, y).is_some(),
            };
            let tick = of_bar.unwrap_or(id.saturating_sub(1));
            let part = parts.add(id as u16, Kind::Button, &name, r);
            (part.help, part.keys, part.enabled) = (help, keys.into(), enabled);
            part.on = match tick {
                words::SMOOTHING_AT => ch.texts.smooth,
                _ => words::TOOLBAR.get(tick).filter(|t| t.checkable).map(|_| ch.texts.checked),
            };
        }
    }

    /// A reader wants `what` done with the part `key`. Some: that is a click there.
    pub(super) fn asked(&mut self, key: Key, what: Asked) -> Option<(i32, i32)> {
        if key.of != 0 {
            let (id, what) = access::of_node(key, what)?;
            self.call(key.of, &mut |t, d| {
                t.asked(id, what, d);
                Took::Yes
            });
            return None;
        }
        match what {
            Asked::Focus if key == PICTURE => self.give_focus(false, false),
            Asked::Press if chrome::tip_ids().contains(&(key.id as usize)) => {
                let r = chrome::tip_rect(&self.chrome, key.id as usize);
                return (r.w > 0 && r.h > 0).then(|| middle(r));
            }
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests;
