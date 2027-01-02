//! The mouse, the keys and the toolbar's actions.

use super::opener::Trigger;
use super::os::{Cursor, Key};
use super::tools::pages::Turn;
use super::view::{Geom, View, ZOOM_STEP};
use super::{arrows, fullscreen, words, App};

impl App {
    /// `on_hover` (1802-1821): the pixel label for client (x, y).
    pub(super) fn hover(&mut self, x: i32, y: i32) {
        let c = self.layout.canvas;
        let text = match &self.picture {
            Some(p) => {
                let h = p.store.header();
                let (ix, iy) = self.view.to_image((x - c.x) as f64, (y - c.y) as f64, c.w as f64, c.h as f64);
                if (0.0..h.width as f64).contains(&ix) && (0.0..h.height as f64).contains(&iy) {
                    let (xi, yi) = (ix as u32, iy as u32);
                    let rgb = if let Some(f) = self.tools.frame(h.width, h.height) {
                        let i = (yi as usize * h.width as usize + xi as usize) * 3;
                        Some([f[i], f[i + 1], f[i + 2]])
                    } else if h.sizeless.is_some() {
                        self.drawn_colour(x - c.x, y - c.y)
                    } else if h.top > 0 {
                        // Held reduced (P4-13): level 0's pixel where a region
                        // of it is read, else none (as Python, whose `full` is None).
                        self.regions.have.as_ref().filter(|_| self.regions.token() == p.token).and_then(|r| r.pixel(xi, yi))
                    } else {
                        let of_row = p.frame.ready_rows(p.store.status(), yi, yi + 1).map(|row| {
                            let i = xi as usize * 3;
                            [row[i], row[i + 1], row[i + 2]]
                        });
                        // (Zeros, where its file has been cut short.)
                        #[cfg(unix)]
                        let of_row = of_row.filter(|_| !dfv_engine::sys::broken(p.frame.as_ptr()));
                        of_row
                    };
                    // With screen conversion: the colour as it is on the
                    // screen (and in a save to sRGB), then the file's own.
                    let shown = match (rgb, self.screen()) {
                        (Some(c), Some(s)) => Some(s.pixel(c)),
                        _ => None,
                    };
                    words::pixel_label(Some((xi as u64, yi as u64)), rgb, shown)
                } else {
                    String::new()
                }
            }
            None => String::new(),
        };
        self.hovers += 1;
        self.chrome.texts.pixel = text;
        #[cfg(unix)]
        self.look_for_loss();
    }

    /// The pointer moved to client (x, y) with no drag: the toolbar's hover,
    /// the tooltips (made now, the first time), the pixel label.
    pub(super) fn on_pointer(&mut self, x: i32, y: i32, buttons: bool) {
        self.track(x, y);
        if self.text_ready && self.chrome.tips.is_none() && self.chrome.has_tip_at(x, y) {
            self.chrome.tips = self.win.tips(&self.chrome);
        }
        self.chrome.texts.hot = self.chrome.button_at(x, y);
        let bar_hot = self.bar.at(x, y);
        if bar_hot != self.bar.hot {
            self.bar.hot = bar_hot;
            self.redraw_bar();
        }
        if self.text_ready && self.chrome.tips.is_none() && bar_hot.is_some() {
            self.chrome.tips = self.win.tips(&self.chrome);
        }
        // The bar is over the canvas: the canvas gets no moves under it.
        let in_canvas = self.in_canvas(x, y) && self.bar.rect().is_none_or(|r| !arrows::inside(r, x, y));
        // The canvas's `mouseMoveEvent` with no button down shows the
        // arrows; its `leaveEvent` hides them unless the pointer is on one.
        if in_canvas && !buttons {
            self.show_arrows();
        }
        let hot = self.arrow_at(x, y);
        if hot != self.arrow_hot {
            self.arrow_hot = hot;
            self.invalidate_arrows();
        }
        if !in_canvas && self.in_canvas_last && hot.is_none() {
            self.hide_arrows();
        }
        self.in_canvas_last = in_canvas;
        // Over an arrow the canvas gets no moves (the arrow is a widget of its own).
        if in_canvas && hot.is_none() {
            self.hover(x, y);
        }
        self.refresh_chrome(false);
    }

    /// The pointer is at client (x, y), and its leaving is to be heard of.
    pub(super) fn track(&mut self, x: i32, y: i32) {
        self.last_pointer = Some((x, y));
        // In test mode the pointer is the test's (posted moves): the system
        // would end the hover at once, the real pointer being elsewhere, so
        // the test posts the leave itself.
        if !self.tracking && !self.test_mode {
            self.tracking = self.win.hear_leave();
        }
    }

    /// The pointer left the window.
    pub(super) fn on_leave(&mut self) {
        self.tracking = false;
        self.forget_pointer();
    }

    /// It is over nothing of the viewer's own any more.
    pub(super) fn forget_pointer(&mut self) {
        self.chrome.texts.hot = None;
        if self.bar.hot.take().is_some() {
            self.redraw_bar();
        }
        if self.arrow_hot.take().is_some() {
            self.invalidate_arrows();
        }
        if self.in_canvas_last {
            self.in_canvas_last = false;
            self.hide_arrows();
        }
        self.refresh_chrome(false);
    }

    /// A left press on a shown arrow: held down until the release. True
    /// when the mouse should be captured.
    pub(super) fn on_arrow_press(&mut self, x: i32, y: i32) -> bool {
        let Some(i) = self.arrow_at(x, y) else { return false };
        self.arrow_down = Some(i);
        self.invalidate_arrows();
        true
    }

    /// The release of a held arrow: a click when over it still (pages -1 / +1).
    pub(super) fn on_arrow_release(&mut self, x: i32, y: i32) -> Option<bool> {
        let i = self.arrow_down.take()?;
        self.invalidate_arrows();
        if self.arrow_at(x, y) == Some(i) {
            let step = self.arrows[i].step as i64;
            self.open_neighbour(step, Trigger::Arrow);
        }
        Some(true)
    }

    /// A press on a toolbar button: held down until the release. True when
    /// the mouse should be captured.
    pub(super) fn on_button_press(&mut self, x: i32, y: i32) -> bool {
        let Some(i) = self.chrome.button_at(x, y) else { return false };
        self.chrome.texts.down = Some(i);
        self.refresh_chrome(false);
        true
    }

    /// The release of a held toolbar button: its action when over it still.
    /// Gives whether a button was held, and whether to update now.
    pub(super) fn on_button_release(&mut self, x: i32, y: i32) -> Option<bool> {
        let i = self.chrome.texts.down.take()?;
        let over = self.chrome.button_at(x, y) == Some(i);
        let mut now = false;
        if over {
            now = words::tool(i).and_then(|t| t.act).is_some_and(|a| self.act(a));
        }
        self.refresh_chrome(false);
        Some(now)
    }

    /// A toolbar action (1393-1408), from the toolbar or the full-screen
    /// bar. True when the window should be updated now.
    pub(super) fn act(&mut self, act: words::Act) -> bool {
        match act {
            words::Act::Fit => self.change_view(|v, g| *v = View::fitted(g)),
            words::Act::OneToOne => self.change_view(|v, g| v.set_zoom(1.0, None, g)),
            words::Act::ZoomOut => self.change_view(|v, g| v.set_zoom(v.zoom / ZOOM_STEP, None, g)),
            words::Act::ZoomIn => self.change_view(|v, g| v.set_zoom(v.zoom * ZOOM_STEP, None, g)),
            words::Act::Open => {
                self.want_dialog = true;
                false
            }
            words::Act::Previous => {
                self.open_neighbour(-1, Trigger::Arrow);
                true
            }
            words::Act::Next => {
                self.open_neighbour(1, Trigger::Arrow);
                true
            }
            words::Act::FullScreen => {
                self.want_full = true;
                false
            }
            words::Act::PageBack | words::Act::PageOn => {
                self.turn_page(if act == words::Act::PageBack { Turn::Back } else { Turn::On });
                true
            }
            words::Act::SaveAs | words::Act::Crop => self.tools_act(act),
            words::Act::Smoothing => self.switch_smoothing(),
        }
    }

    /// A press on an entry of the full-screen bar: held down until the
    /// release. True when the mouse should be captured.
    pub(super) fn on_bar_press(&mut self, x: i32, y: i32) -> bool {
        let Some(i) = self.bar.at(x, y) else {
            // On the bar but not on an entry: nothing (not a pan of the canvas under it).
            return self.bar.rect().is_some_and(|r| arrows::inside(r, x, y));
        };
        self.bar.down = Some(i);
        self.redraw_bar();
        true
    }

    /// The release of a held bar entry: its action when over it still (the
    /// exit button leaves full screen).
    pub(super) fn on_bar_release(&mut self, x: i32, y: i32) -> Option<bool> {
        let i = self.bar.down.take()?;
        self.redraw_bar();
        if self.bar.at(x, y) != Some(i) {
            return Some(false);
        }
        Some(match fullscreen::entry_act(i) {
            Some(a) => self.act(a),
            None if i == fullscreen::EXIT => {
                self.want_full = true;
                false
            }
            None => false,
        })
    }

    // -------------------------------------------------------------- input (§6.1, §6.2)

    /// The pointer's shape over the client area; None: the usual arrow.
    pub(super) fn cursor(&self) -> Option<Cursor> {
        match self.drag {
            Some(_) => Some(Cursor::Grab),
            // The arrows' pointing hand (`PointingHandCursor`).
            None => self.tools.cursor.or_else(|| self.last_pointer.and_then(|(x, y)| self.arrow_at(x, y)).map(|_| Cursor::Hand)),
        }
    }

    /// Client px to canvas device px.
    fn to_canvas(&self, x: i32, y: i32) -> (f64, f64) {
        let c = self.layout.canvas;
        ((x - c.x) as f64, (y - c.y) as f64)
    }

    fn in_canvas(&self, x: i32, y: i32) -> bool {
        let c = self.layout.canvas;
        x >= c.x && x < c.x + c.w && y >= c.y && y < c.y + c.h
    }

    /// A view change through `f`, when there is a picture. True when the
    /// window should be updated now.
    pub(super) fn change_view(&mut self, f: impl FnOnce(&mut View, &Geom)) -> bool {
        let Some(g) = self.geom() else { return false };
        let mut v = self.view;
        f(&mut v, &g);
        self.apply_view(v)
    }

    /// A button pressed on the canvas starts a pan (`Canvas.press` without
    /// the crop box: every button pans). True when the mouse should be captured.
    pub(super) fn on_press(&mut self, x: i32, y: i32) -> bool {
        if self.picture.is_none() || !self.in_canvas(x, y) || self.bar.rect().is_some_and(|r| arrows::inside(r, x, y)) {
            return false;
        }
        self.drag = Some(self.to_canvas(x, y));
        self.win.cursor(Cursor::Grab);
        true
    }

    /// `Canvas.move`: while panning, pan by the pointer's step.
    pub(super) fn on_move(&mut self, x: i32, y: i32) -> bool {
        let Some((px, py)) = self.drag else { return false };
        self.last_pointer = Some((x, y));
        // Qt's canvas has the mouse while a button is held: `hovered` also
        // outside it (an empty label there).
        self.hover(x, y);
        let (x, y) = self.to_canvas(x, y);
        self.drag = Some((x, y));
        let now = self.change_view(|v, g| v.pan_by(px - x, py - y, g));
        self.refresh_chrome(false);
        now
    }

    /// `Canvas.release`.
    pub(super) fn on_release(&mut self) -> bool {
        let was = self.drag.take().is_some();
        if was {
            self.win.cursor(Cursor::Arrow);
        }
        was
    }

    /// `Canvas.double_click` (a left double-click on the canvas).
    pub(super) fn on_double_click(&mut self, x: i32, y: i32) -> bool {
        if !self.in_canvas(x, y) {
            return false;
        }
        let at = self.to_canvas(x, y);
        self.change_view(|v, g| v.double_click(at, g))
    }

    /// `Canvas.wheelEvent`: `delta` in 1/120 notches at client (x, y), when
    /// the pointer is over the canvas.
    pub(super) fn on_wheel(&mut self, x: i32, y: i32, delta: i32) -> bool {
        // Not over the full-screen bar (a toolbar over the canvas, not part of it).
        if delta == 0 || !self.in_canvas(x, y) || self.bar.rect().is_some_and(|r| arrows::inside(r, x, y)) {
            return false;
        }
        let at = self.to_canvas(x, y);
        self.change_view(|v, g| v.wheel(delta as f64, at, g))
    }

    /// `Canvas.keyPressEvent`'s arrows: pan 10% of the canvas's width (50%
    /// with Shift), along either axis. None when `key` is not one of them.
    pub(super) fn on_arrow(&mut self, key: Key, shift: bool) -> Option<bool> {
        let (dx, dy) = match key {
            Key::Left => (-1.0, 0.0),
            Key::Right => (1.0, 0.0),
            Key::Up => (0.0, -1.0),
            Key::Down => (0.0, 1.0),
            _ => return None,
        };
        Some(self.change_view(|v, g| {
            let step = g.cw * if shift { 0.5 } else { 0.1 };
            v.pan_by(dx * step, dy * step, g);
        }))
    }

    /// The toolbar's keys, as characters (§6.2): F and 0 fit, 1 100%, -
    /// zoom out, + and = zoom in; C the crop tool, and S smoothing while the picture
    /// is enlarged. None when the character is not one of them.
    pub(super) fn on_char(&mut self, ch: char) -> Option<bool> {
        Some(match ch {
            'f' | 'F' | '0' => self.change_view(|v, g| *v = View::fitted(g)),
            '1' => self.change_view(|v, g| v.set_zoom(1.0, None, g)),
            '-' => self.change_view(|v, g| v.set_zoom(v.zoom / ZOOM_STEP, None, g)),
            '+' | '=' => self.change_view(|v, g| v.set_zoom(v.zoom * ZOOM_STEP, None, g)),
            'c' | 'C' => self.act(words::Act::Crop),
            's' | 'S' if self.smoothable() => self.act(words::Act::Smoothing),
            _ => return None,
        })
    }
}
