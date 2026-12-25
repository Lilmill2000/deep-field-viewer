//! 1.1.0's keys and clicks while its crop tool is open, done to this one: each step of
//! `../tables/crop.txt` leaves the window as it left that one.

use super::super::close;
use super::super::panel::{id, WIDTH};
use super::super::save::tests::{photo, tiff};
use super::tests::{Rig, CTRL, NONE, SHIFT};
use super::*;
use crate::viewer::words::{ctrl, VIEW_HINT};
use crate::viewer::app_events::{double_clicked, moved, pressed, released, sized};
use crate::viewer::os::{Answer, Ask};

/// What this window does otherwise, on purpose. C during a save: 1.1.0 writes its hint
/// over the line that says what is being saved; here that line stays.
fn otherwise(column: usize, here: &str, there: &str) -> bool {
    column == LINE && here.starts_with("Saving ") && [CROP_HINT, VIEW_HINT].iter().any(|h| *there == h.replace(ctrl!(), "Ctrl"))
}

/// Between the canvas and the panel.
const EDGE: i32 = 6;

/// The columns' places.
const CANVAS: usize = 1;
const LINE: usize = 5;

/// A step's columns, as the tables have them.
type Look = [String; 8];

struct Hand {
    rig: Rig,
    /// Where a button went down and where it is now, and whether it is the left one.
    at: (i32, i32),
    to: (i32, i32),
    left: bool,
    /// The window's close button was pressed, and asked about.
    closed: bool,
}

impl Hand {
    fn place(&self, p: &str) -> (i32, i32) {
        let grip = |u, v| self.rig.on_the_box((u, v));
        match p {
            "mid" => grip(0.0, 0.0),
            "nw" => grip(-1.0, -1.0),
            "n" => grip(0.0, -1.0),
            "ne" => grip(1.0, -1.0),
            "e" => grip(1.0, 0.0),
            "se" => grip(1.0, 1.0),
            "s" => grip(0.0, 1.0),
            "sw" => grip(-1.0, 1.0),
            "w" => grip(-1.0, 0.0),
            "beside" => {
                let c = self.rig.v.app(|a| a.layout.canvas);
                (c.x + 20, c.y + c.h - 21)
            }
            "turn" => {
                // Out from the top edge, or inside when there is no room.
                let (zoom, c) = self.rig.v.app(|a| (a.view.zoom, a.layout.canvas));
                let [_, _, _, h, angle] = self.rig.crop().unwrap();
                let ((x, y), (sin, cos)) = (self.rig.point((0.0, -1.0)), angle.to_radians().sin_cos());
                let out = |by: f64| (x + sin * by, y - cos * by);
                let fits = |(x, y): (f64, f64)| {
                    let (x, y) = (x - c.x as f64, y - c.y as f64);
                    x >= 7.0 && y >= 7.0 && x <= c.w as f64 - 7.0 && y <= c.h as f64 - 7.0
                };
                let (x, y) = if fits(out(28.0)) { out(28.0) } else { out(-(h * zoom * 0.3).min(28.0)) };
                (x.floor() as i32, y.floor() as i32)
            }
            _ => panic!("{p}"),
        }
    }

    fn step(&mut self, step: &str) {
        let (rig, win) = (&self.rig, self.rig.win());
        let mut of: Vec<&str> = step.split(' ').collect();
        let mods = match of.last() {
            Some(&"shift") => SHIFT,
            Some(&"ctrl") => CTRL,
            _ => NONE,
        };
        if mods != NONE {
            of.pop();
        }
        let n = |i: usize| of[i].parse::<i32>().unwrap();
        match of[0] {
            // (The canvas's size comes with each line.)
            "size" => {}
            "key" => {
                let k = match of[1] {
                    "Left" => Key::Left,
                    "Right" => Key::Right,
                    "Up" => Key::Up,
                    "Down" => Key::Down,
                    "Esc" => Key::Escape,
                    "Enter" => Key::Enter,
                    "Space" => Key::Char(' '),
                    "Home" => Key::Home,
                    "End" => Key::End,
                    "PageDown" => Key::PageDown,
                    "PageUp" => Key::PageUp,
                    "F11" => Key::F11,
                    "Backspace" => Key::Backspace,
                    "Delete" => Key::Delete,
                    c => Key::Char(c.chars().next().unwrap()),
                };
                rig.key(k, mods);
            }
            "button" => {
                let act = match of[1] {
                    "open" => Act::Open,
                    "save" => Act::SaveAs,
                    "before" => Act::Previous,
                    "next" => Act::Next,
                    "fit" => Act::Fit,
                    "one" => Act::OneToOne,
                    "less" => Act::ZoomOut,
                    "more" => Act::ZoomIn,
                    "crop" => Act::Crop,
                    _ => Act::FullScreen,
                };
                rig.click_at(rig.button(act).unwrap());
            }
            "hover" => {
                let (x, y) = self.place(of[1]);
                moved(win, x, y, false, NONE);
            }
            "press" => {
                (self.at, self.left) = (self.place(of[1]), of.len() == 2);
                moved(win, self.at.0, self.at.1, false, NONE);
                pressed(win, self.at.0, self.at.1, self.left, NONE);
            }
            "to" => {
                self.to = (self.at.0 + n(1), self.at.1 + n(2));
                moved(win, self.to.0, self.to.1, true, mods);
            }
            "up" => released(win, self.to.0, self.to.1, self.left, NONE),
            "double" => {
                let (x, y) = self.place(of[1]);
                pressed(win, x, y, true, NONE);
                released(win, x, y, true, NONE);
                double_clicked(win, x, y, NONE);
                released(win, x, y, true, NONE);
            }
            "wheel" => rig.wheel(self.place(of[1]), 120 * n(2), mods),
            "panel" | "focus" => {
                let id = match of[1] {
                    "format" => id::FORMAT,
                    "colour" => id::COLOUR,
                    "across" => id::ACROSS,
                    "crop" => id::CROP,
                    "screen" => id::RESOLUTION,
                    "print" => id::PRINT,
                    "free" => id::FREEFORM,
                    "thirds" => id::THIRDS,
                    "safe" => id::SAFE,
                    "angle" => id::ANGLE,
                    "largest" => id::LARGEST,
                    "centre" => id::CENTRE,
                    "level" => id::LEVEL,
                    _ => panic!("{step}"),
                };
                if of[0] == "panel" {
                    rig.click(id);
                } else {
                    rig.v.app(|a| a.tools_tab(false));
                    rig.panel(|p| p.host.tree.focus = Some(id));
                }
                if of[0] == "panel" && id == id::ANGLE {
                    rig.key(Key::Char('a'), CTRL);
                }
            }
            "type" => rig.typed(of[1]),
            "enter" => drop(rig.key(Key::Enter, NONE)),
            "hold" => {
                rig.tool(|t| t.saver.hold(true));
                rig.format("tiff");
                rig.answer(Answer::File { path: rig.dir.join(of[1]), filter: 0 });
                // (By the button: nothing of the panel had the keyboard before.)
                rig.click(id::EXPORT_NOW);
                rig.v.app(|a| a.tools_press(Pointer::Press, a.layout.canvas.x + 1, a.layout.canvas.y + 1, false, NONE));
            }
            "cancelled" => {
                Saver::let_go();
                rig.wait();
                rig.tool(|t| t.saver.hold(false));
            }
            "close" => {
                win.close();
                rig.quiet();
                rig.press(close::KEEP);
                self.closed = true;
            }
            _ => panic!("{step}"),
        }
        rig.quiet();
        if !rig.tool(|t| t.saver.state().busy) {
            rig.until_there();
        }
    }

    /// The canvas gets the size that 1.1.0's had.
    fn room(&self, canvas: &str) {
        let (w, h) = canvas.split_once(' ').unwrap();
        let want = (w.parse::<i32>().unwrap(), h.parse::<i32>().unwrap());
        let (c, full) = self.rig.v.app(|a| (a.layout.canvas, a.full));
        if (c.w, c.h) != want {
            let panel = if self.rig.is_open() { WIDTH as i32 + EDGE } else { 0 };
            self.rig.win().seen(|s| {
                s.client = (want.0 + panel, s.client.1 + want.1 - c.h);
                if full {
                    s.screen = s.client;
                }
            });
            sized(self.rig.win());
            self.rig.quiet();
        }
    }

    fn look(&mut self, step: &str) -> Look {
        let rig = &self.rig;
        let (saving, open) = (rig.tool(|t| t.saver.state().busy), rig.is_open());
        let words = |v: &[f64]| v.iter().map(|v| format!("{v}")).collect::<Vec<_>>().join(" ");
        let asked = rig.asked().into_iter().map(|a| match a {
            Ask::Open { title, .. } | Ask::Folder { title, .. } | Ask::Save { title, .. } => title,
            Ask::Message { text, .. } => text,
        });
        let asked: Vec<String> = asked.chain(std::mem::take(&mut self.closed).then(|| "close".into())).collect();
        let cursor = match rig.v.app(|a| a.cursor()) {
            _ if !step.starts_with("hover") => "",
            None | Some(Cursor::Arrow) => "arrow",
            Some(Cursor::Hand) => "hand",
            Some(Cursor::Grab) => "grab",
            Some(Cursor::Move) => "move",
            Some(Cursor::SizeNwSe) => "nwse",
            Some(Cursor::SizeNeSw) => "nesw",
            Some(Cursor::SizeVertical) => "vertical",
            Some(Cursor::SizeHorizontal) => "horizontal",
            Some(Cursor::Cross) => "cross",
            Some(Cursor::Text) => "text",
        };
        // (1.1.0 says so of a Mac's Command, too.)
        let line = rig.line().replace(ctrl!(), "Ctrl");
        rig.v.app(|a| {
            let (v, c) = (a.view, a.layout.canvas);
            [
                [open, a.full, v.fitted, saving].map(|on| if on { '1' } else { '0' }).iter().collect(),
                format!("{} {}", c.w, c.h),
                String::new(),
                if v.fitted { String::new() } else { words(&[v.zoom, v.cx, v.cy]) },
                String::new(),
                if line.starts_with("Loaded ") { "Loaded ...".into() } else { line },
                asked.join("|"),
                cursor.into(),
            ]
        })
        .into_iter()
        .enumerate()
        .map(|(i, text)| match i {
            2 => rig.crop().map_or(String::new(), |b| words(&b)),
            4 => rig.name(),
            _ => text,
        })
        .collect::<Vec<_>>()
        .try_into()
        .unwrap()
    }
}

/// The same words; numbers may differ in what rounding leaves.
fn alike(a: &str, b: &str) -> bool {
    let numbers = |s: &str| s.split(' ').map(|n| n.parse::<f64>().ok()).collect::<Option<Vec<_>>>();
    match (numbers(a), numbers(b)) {
        (Some(a), Some(b)) => a.len() == b.len() && a.iter().zip(&b).all(|(a, b)| (a - b).abs() <= 1e-7 * a.abs().max(1.0)),
        _ => a == b,
    }
}

/// (`DFV_STEPS`: a table of other random steps, from `make_crop.py SEED FILE`.)
#[test]
fn keys_and_clicks_as_1_1_0_has_them() {
    let table = std::env::var_os("DFV_STEPS").map_or(include_str!("../tables/crop.txt").into(), |f| std::fs::read_to_string(f).unwrap());
    let dir = crate::viewer::app_start::pictures("crop-before", &[]);
    for (name, w, h) in [("1.tif", 3000, 2000), ("2.tif", 1200, 1500), ("3.tif", 2400, 700)] {
        std::fs::write(dir.join(name), tiff(w, h, 8, None, photo)).unwrap();
    }
    let rig = Rig::of(dir, "1.tif", (1300, 900), 96);
    // (So that it says what it says while nothing happens.)
    rig.c();
    rig.c();
    let mut hand = Hand { rig, at: (0, 0), to: (0, 0), left: true, closed: false };
    let (mut was, mut steps, mut wrong): (Look, _, _) = (Look::default(), 0, vec![]);
    let mut on_purpose = 0;
    for line in table.lines().skip(1) {
        let columns: Vec<&str> = line.split('\t').collect();
        let ("look", step) = (columns[0], columns[1]) else { panic!("{line}") };
        for (was, now) in was.iter_mut().zip(&columns[2..]) {
            if *now != "~" {
                *was = now.to_string();
            }
        }
        hand.step(step);
        hand.room(&was[CANVAS]);
        let look = hand.look(step);
        steps += 1;
        let others: Vec<usize> = (0..look.len()).filter(|&i| !alike(&look[i], &was[i])).collect();
        if others.iter().any(|&i| !otherwise(i, &look[i], &was[i])) {
            wrong.push(format!("{steps} {step}:\n  1.1.0 {was:?}\n  here  {look:?}"));
        }
        on_purpose += !others.is_empty() as u32;
    }
    println!("{steps} steps, {on_purpose} of them otherwise on purpose");
    assert!(wrong.is_empty(), "{} of {steps}:\n{}", wrong.len(), wrong[..wrong.len().min(25)].join("\n"));
    assert!(steps > 600);
    hand.rig.end();
}
