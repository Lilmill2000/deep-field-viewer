//! The one table of the controls' colours and sizes: 1.1.0's dark palette
//! (`Style::dark`), or what the user has set in Windows for all programs, a
//! contrast theme and the size of the text (`Style::of`; `os::wants` reads them).
//! Everything the controls draw takes its colours from here, those of a control
//! under the pointer or held down too: they are mixed from the table's. The strips,
//! which `chrome` draws with constants of its own, go through `strips`.

use std::cell::Cell;

use crate::viewer::chrome::{AMBER, BASE, BUTTON, CHIP_BORDER, TEXT};
use crate::viewer::render::{scaled, WINDOW};

/// What a colour is used for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Role {
    /// Behind everything.
    Window,
    /// Behind what can be typed in or picked from.
    Field,
    Button,
    Frame,
    #[default]
    Text,
    /// Words that matter less, and those of a control that is off.
    Dim,
    /// The keyboard's node, a tick, what is picked.
    Highlight,
    /// The read-outs: fine, worth a look, wrong.
    Good,
    Warn,
    Bad,
    /// Words, and a tick's mark, on `Highlight`.
    Picked,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub dpi: u32,
    /// The size of the words, 1.0 for the usual.
    pub text: f64,
    /// By `Role`, in its order.
    pub colours: [[u8; 3]; 11],
}

/// The colours of a contrast theme, as Windows has them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Table {
    pub window: [u8; 3],
    pub text: [u8; 3],
    pub button: [u8; 3],
    /// Of what is off.
    pub dim: [u8; 3],
    pub highlight: [u8; 3],
    /// Words on `highlight`.
    pub picked: [u8; 3],
}

/// What the user has set for all programs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wants {
    /// None: no contrast theme is on, the colours are ours.
    pub contrast: Option<Table>,
    /// The size of the text, 1.0 to 2.25.
    pub text: f64,
}

impl Wants {
    pub const NOTHING: Wants = Wants { contrast: None, text: 1.0 };
}

thread_local! {
    /// What is set now, and how often it has become another. (Of the window's
    /// thread: no other draws words.)
    static WANTS: Cell<(u32, Wants)> = const { Cell::new((0, Wants::NOTHING)) };
}

/// The user has set this. False: it was so already.
pub fn want(wants: Wants) -> bool {
    let (times, was) = WANTS.get();
    if was != wants {
        WANTS.set((times + 1, wants));
    }
    was != wants
}

/// What is set, with a number that is another when that is.
pub fn wanted() -> (u32, Wants) {
    WANTS.get()
}

impl Style {
    /// As the user has set it.
    pub fn of(dpi: u32, wants: &Wants) -> Style {
        let colours = wants.contrast.as_ref().map_or(Style::dark(dpi).colours, readable);
        Style { dpi, text: wants.text, colours }
    }

    /// 1.1.0's colours (`dark_palette`, deep_field_viewer.py:2950), as the
    /// toolbar and the status bar have them. Two differ, so that words can be
    /// read (4.5 to 1, the test below): what is off has the colour of 1.1.0's
    /// small notes (#9a9aa2) and not its (120, 120, 126), and `Highlight` is a
    /// little darker than its (64, 120, 220).
    pub fn dark(dpi: u32) -> Style {
        Style {
            dpi,
            text: 1.0,
            colours: [
                WINDOW,
                BASE,
                BUTTON,
                CHIP_BORDER,
                TEXT,
                [0x9a, 0x9a, 0xa2],
                [60, 115, 214],
                [0x56, 0xd3, 0x64],
                AMBER,
                [0xff, 0x6b, 0x6b],
                [255, 255, 255],
            ],
        }
    }

    pub fn colour(&self, role: Role) -> [u8; 3] {
        self.colours[role as usize]
    }

    /// A face (`Button`, `Field`) under the pointer.
    pub fn hot(&self, face: Role) -> [u8; 3] {
        mix(self.colour(face), self.colour(Role::Text), 0.1)
    }

    /// A face held down (as `chrome::pressed`); a tick's, which has the
    /// highlight's colour already, a step back from it.
    pub fn held(&self, face: Role) -> [u8; 3] {
        match face {
            Role::Highlight => mix(self.colour(face), self.colour(Role::Window), 0.25),
            _ => mix(self.colour(face), self.colour(Role::Highlight), 0.4),
        }
    }

    /// The line around something small to click, which has to be seen better
    /// than a frame: a tick's box, a radio's ring.
    pub fn outline(&self) -> [u8; 3] {
        // (A contrast theme has no colour of its own for lines: they have the words'.)
        if self.colour(Role::Frame) == self.colour(Role::Text) {
            return self.colour(Role::Text);
        }
        mix(self.colour(Role::Field), self.colour(Role::Text), 0.6)
    }

    /// The line around a group, which only keeps things together.
    pub fn faint(&self) -> [u8; 3] {
        mix(self.colour(Role::Window), self.colour(Role::Frame), 0.5)
    }

    /// A length at 96 dpi in pixels. What holds words is as high as they are
    /// (`Letters::height`) and more, so it grows with `text` too.
    pub fn px(&self, logical: f64) -> i32 {
        scaled(logical, self.dpi)
    }

    /// The width of a line that is thin at any dpi.
    pub fn line(&self) -> i32 {
        self.px(1.0).max(1)
    }

    /// The dpi at which the usual font has the words' size.
    pub fn font_dpi(&self) -> u32 {
        ((self.dpi as f64 * self.text).round() as u32).max(1)
    }
}

/// `a` with `share` (0 to 1) of `b` in it.
pub fn mix(a: [u8; 3], b: [u8; 3], share: f64) -> [u8; 3] {
    std::array::from_fn(|i| (a[i] as f64 + (b[i] as f64 - a[i] as f64) * share).round() as u8)
}

/// The colours by `Role` from a contrast theme: its own, but for those that can't be
/// read on each other. (The user may have made it, and Windows doesn't look.)
fn readable(t: &Table) -> [[u8; 3]; 11] {
    let table = |window, button, text, dim, highlight, picked| {
        let colours = [window, window, button, text, text, dim, highlight, text, text, text, picked];
        Style { colours, ..Style::dark(96) }
    };
    let bad = |s: &Style| pairs(s).iter().filter(|(_, a, b, need)| contrast(*a, *b) < *need).count();
    let mut now = table(t.window, t.button, t.text, t.dim, t.highlight, t.picked);
    // One thing after the other, where it helps.
    let fixes: [fn(&mut Style); 3] = [
        |s| s.colours[Role::Button as usize] = s.colour(Role::Window),
        |s| s.colours[Role::Dim as usize] = s.colour(Role::Text),
        |s| (s.colours[Role::Highlight as usize], s.colours[Role::Picked as usize]) = (s.colour(Role::Text), s.colour(Role::Window)),
    ];
    for fix in fixes {
        let mut next = now.clone();
        fix(&mut next);
        if bad(&next) < bad(&now) {
            now = next;
        }
    }
    if bad(&now) > 0 {
        let (black, white) = ([0; 3], [255; 3]);
        let light = contrast(t.window, black) > contrast(t.window, white);
        let (window, text) = if light { (white, black) } else { (black, white) };
        now = table(window, window, text, text, text, window);
    }
    now.colours
}

/// The dpi at which the strips and their words are drawn over a window `w` pixels wide:
/// as large as the user wants the text, as far as the toolbar has room.
pub fn strip_dpi(w: i32, dpi: u32) -> u32 {
    /// At 96 dpi, with the switch for smoothing: chrome's table and the tests there. (In
    /// full screen it is 575 then, which only a screen of 1280 hasn't at the largest text.)
    const TOOLBAR: f64 = 533.0;
    let text = WANTS.get().1.text;
    let room = w as f64 * 96.0 / dpi.max(1) as f64 / TOOLBAR;
    if text <= 1.0 || room <= 1.0 {
        return dpi;
    }
    // (In steps, or there would be another font for each pixel of the window's width.)
    let text = if room < text { (room * 20.0).floor() / 20.0 } else { text };
    (dpi as f64 * text).round() as u32
}

/// The colour of words on the canvas, which is dark whatever the theme.
pub fn on_canvas(c: [u8; 3]) -> [u8; 3] {
    if WANTS.get().1.contrast.is_some() { [255; 3] } else { c }
}

/// What stands for colour `c` of the strips' (`chrome`'s constants) in a contrast
/// theme. Without one it stays.
pub fn strips(c: [u8; 3]) -> [u8; 3] {
    use crate::viewer::chrome::{pressed, EMPTY_TEXT, HIGHLIGHT};
    let (_, wants) = WANTS.get();
    if wants.contrast.is_none() {
        return c;
    }
    let s = Style::of(96, &wants);
    // (`BUTTON` is a button under the pointer there, and a chip's face.)
    let roles = [(WINDOW, Role::Window), (TEXT, Role::Text), (HIGHLIGHT, Role::Highlight), (AMBER, Role::Warn), (CHIP_BORDER, Role::Frame), (EMPTY_TEXT, Role::Dim)];
    match roles.iter().find(|r| r.0 == c) {
        Some((_, role)) => s.colour(*role),
        None if c == BUTTON => s.hot(Role::Button),
        None if c == BASE => s.hot(Role::Field),
        None if c == pressed() => s.held(Role::Button),
        None => c,
    }
}

/// How well one colour is told from another: 1 (the same) to 21 (black and
/// white), by the rule of WCAG 2. Words need 4.5, lines and marks 3.
pub fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
    let light = |c: [u8; 3]| {
        let part = |v: u8| {
            let v = v as f64 / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * part(c[0]) + 0.7152 * part(c[1]) + 0.0722 * part(c[2]) + 0.05
    };
    let (a, b) = (light(a), light(b));
    a.max(b) / a.min(b)
}

/// Every pair of colours that a control draws on each other, and what it needs.
fn pairs(s: &Style) -> Vec<(&'static str, [u8; 3], [u8; 3], f64)> {
    use Role::*;
    let c = |r| s.colour(r);
    let words = 4.5;
    let marks = 3.0;
    let mut pairs = vec![
        ("words on a button", c(Text), c(Button), words),
        ("words on a button under the pointer", c(Text), s.hot(Button), words),
        ("words on a button held", c(Text), s.held(Button), words),
        ("words in a field", c(Text), c(Field), words),
        ("words in a field under the pointer", c(Text), s.hot(Field), words),
        ("words in a drop-down held", c(Text), s.held(Field), words),
        ("words in a field that is off", c(Dim), c(Window), words),
        ("small words in a field", c(Dim), c(Field), words),
        ("picked words, a tick's mark", c(Picked), c(Highlight), words),
        ("the mark of a tick held", c(Picked), s.held(Highlight), marks),
        ("the keyboard's frame", c(Highlight), c(Window), marks),
        ("a tick's box", s.outline(), c(Window), marks),
        ("a tick's empty inside", s.outline(), c(Field), marks),
        ("the mark of a tick that is off", c(Dim), c(Window), marks),
    ];
    for role in [Text, Dim, Good, Warn, Bad] {
        pairs.push(("words", c(role), c(Window), words));
    }
    pairs
}

/// Windows' own contrast themes, for the tests: a light one and three dark ones.
#[cfg(test)]
pub mod themes {
    use super::Table;

    pub const DESERT: Table = Table { window: [255, 250, 239], text: [61; 3], button: [255, 250, 239], dim: [103; 3], highlight: [144, 57, 9], picked: [255, 245, 227] };
    pub const AQUATIC: Table = Table { window: [32; 3], text: [255; 3], button: [32; 3], dim: [166; 3], highlight: [142, 227, 240], picked: [38, 59, 80] };
    pub const DUSK: Table = Table { window: [45, 50, 54], text: [255; 3], button: [45, 50, 54], dim: [166; 3], highlight: [161, 191, 222], picked: [33, 45, 59] };
    pub const NIGHT: Table = Table { window: [0; 3], text: [255; 3], button: [0; 3], dim: [166; 3], highlight: [214, 180, 253], picked: [43; 3] };
    pub const ALL: [Table; 4] = [DESERT, AQUATIC, DUSK, NIGHT];
}

/// What can't be read or seen with this table.
#[cfg(test)]
pub fn unreadable(s: &Style) -> Vec<String> {
    let bad = pairs(s).into_iter().filter(|(_, a, b, need)| contrast(*a, *b) < *need);
    bad.map(|(what, a, b, need)| format!("{what}: {a:?} on {b:?} is {:.2}, needs {need}", contrast(a, b))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_is_wcags() {
        assert_eq!(contrast([0; 3], [255; 3]), 21.0);
        assert_eq!(contrast([9, 8, 7], [9, 8, 7]), 1.0);
        // #767676 on white, the usual example of the lightest grey that will do.
        assert!((contrast([0x76; 3], [255; 3]) - 4.54).abs() < 0.005);
        assert!(contrast([0x77; 3], [255; 3]) < 4.5);
    }

    #[test]
    fn everything_can_be_read() {
        assert_eq!(unreadable(&Style::dark(96)), [""; 0]);
        // Tables of the kind R7 gets from Windows: black and light ones.
        let table = |window, text, dim, highlight, picked| Style {
            colours: [window, window, window, text, text, dim, highlight, text, text, text, picked],
            ..Style::dark(96)
        };
        let dark = table([0; 3], [255; 3], [166; 3], [214, 180, 253], [43; 3]);
        assert_eq!(unreadable(&dark), [""; 0]);
        let light = table([255, 250, 239], [32; 3], [103; 3], [144, 57, 9], [255, 245, 227]);
        assert_eq!(unreadable(&light), [""; 0]);
        // And the test sees what is wrong: 1.1.0's own colours.
        let mut old = Style::dark(96);
        old.colours[Role::Dim as usize] = [120, 120, 126];
        old.colours[Role::Highlight as usize] = [64, 120, 220];
        assert_eq!(unreadable(&old).len(), 4, "{:?}", unreadable(&old));
    }

    #[test]
    fn sizes() {
        let s = Style { text: 1.5, ..Style::dark(144) };
        assert_eq!((s.px(10.0), s.line(), s.font_dpi()), (15, 2, 216));
        let none = Style { text: f64::NAN, ..Style::dark(0) };
        assert_eq!((none.px(10.0), none.line(), none.font_dpi()), (0, 1, 1));
        assert_eq!(mix([0, 100, 255], [255, 0, 255], 0.5), [128, 50, 255]);
        assert_eq!(Style::dark(96).colour(Role::Picked), [255; 3]);
    }
}
