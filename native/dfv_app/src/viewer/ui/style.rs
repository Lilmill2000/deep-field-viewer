//! The one table of the controls' colours and sizes: 1.1.0's dark palette
//! (`Style::dark`); R7 fills it from Windows' high-contrast colours and "Text
//! size". Everything the controls draw takes its colours from here, those of a
//! control under the pointer or held down too: they are mixed from the table's.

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

impl Style {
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

/// How well one colour is told from another: 1 (the same) to 21 (black and
/// white), by the rule of WCAG 2. Words need 4.5, lines and marks 3.
#[cfg(test)]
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

/// What can't be read or seen with this table: every pair of colours that a
/// control draws on each other, against what it needs. (For R7's tables too.)
#[cfg(test)]
pub fn unreadable(s: &Style) -> Vec<String> {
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
    let bad = pairs.into_iter().filter(|(_, a, b, need)| contrast(*a, *b) < *need);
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
