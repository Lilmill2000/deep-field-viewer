//! What the user's hands do, as Windows tells the viewer of it (`win32.rs`).
//!
//! - **Keys:** a key that types gives what it typed, in the user's own layout
//!   and with the dead key before it; with Ctrl (Command on macOS) held a letter
//!   or a digit is the key itself.
//! - **The wheel and the touchpad** in 120ths of a notch, **a second press** soon
//!   after the first at the same place, and **the files** of what was dropped.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ::winit::event::{KeyEvent, MouseScrollDelta};
use ::winit::keyboard::{Key as Theirs, KeyCode, ModifiersState, NamedKey, PhysicalKey};

use super::super::{Key, Mods};
use crate::viewer::view::WHEEL_STEP;

/// Shift, and Ctrl or Command.
pub fn mods(state: ModifiersState) -> Mods {
    let ctrl = if cfg!(target_os = "macos") { state.meta_key() } else { state.control_key() };
    Mods { shift: state.shift_key(), ctrl }
}

/// What a key that went down is, one after the other: a key can type several
/// characters. Nothing for a key that does nothing here.
pub fn keys(event: &KeyEvent, state: ModifiersState, ctrl: bool) -> Vec<Key> {
    if let Theirs::Named(name) = &event.logical_key {
        if let Some(key) = named(*name) {
            return vec![key];
        }
    }
    if ctrl {
        return letter(event).map(Key::Char).into_iter().collect();
    }
    // Alt and the system's own key make a command of the letter, not a letter.
    // (macOS types with Option; its Control is the system's.)
    let command = if cfg!(target_os = "macos") { state.control_key() } else { state.alt_key() || state.meta_key() };
    if command {
        return Vec::new();
    }
    let typed = event.text.as_deref().unwrap_or("");
    typed.chars().filter(|c| !c.is_control()).map(Key::Char).collect()
}

fn named(name: NamedKey) -> Option<Key> {
    Some(match name {
        NamedKey::Enter => Key::Enter,
        NamedKey::Escape => Key::Escape,
        NamedKey::Tab => Key::Tab,
        NamedKey::Backspace => Key::Backspace,
        NamedKey::Delete => Key::Delete,
        NamedKey::ArrowLeft => Key::Left,
        NamedKey::ArrowRight => Key::Right,
        NamedKey::ArrowUp => Key::Up,
        NamedKey::ArrowDown => Key::Down,
        NamedKey::Home => Key::Home,
        NamedKey::End => Key::End,
        NamedKey::PageUp => Key::PageUp,
        NamedKey::PageDown => Key::PageDown,
        NamedKey::F11 => Key::F11,
        _ => return None,
    })
}

/// The letter or digit of the key: as the layout has it, or, where that is
/// another alphabet or a sign (Russian, the digits of a French keyboard), as
/// its place on the keyboard has it.
fn letter(event: &KeyEvent) -> Option<char> {
    let own = match &event.key_without_modifiers {
        Theirs::Character(s) => s.chars().next(),
        _ => None,
    };
    let own = own.map(|c| c.to_ascii_lowercase()).filter(|c| c.is_ascii_alphanumeric() || *c == ',');
    own.or_else(|| match event.physical_key {
        PhysicalKey::Code(code) => place(code),
        _ => None,
    })
}

fn place(code: KeyCode) -> Option<char> {
    use KeyCode::*;
    const LETTERS: [KeyCode; 26] = [
        KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM, KeyN, KeyO, KeyP, KeyQ, KeyR, KeyS,
        KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ,
    ];
    const DIGITS: [KeyCode; 10] = [Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9];
    let at = |all: &[KeyCode], first: u8| all.iter().position(|c| *c == code).map(|i| (first + i as u8) as char);
    at(&LETTERS, b'a').or_else(|| at(&DIGITS, b'0')).or((code == Comma).then_some(','))
}

/// How far two fingers move on a touchpad, in logical pixels, for what one
/// notch of a wheel does.
const NOTCH: f64 = 60.0;

/// How far a wheel or a touchpad turned, 120 for a notch of the wheel away from
/// the user: up and down, or else to the sides with the sign Windows' has when
/// the viewer hears of it.
pub fn turned(delta: MouseScrollDelta, scale: f64) -> f64 {
    let (x, y) = match delta {
        MouseScrollDelta::LineDelta(x, y) => (x as f64 * 120.0, y as f64 * 120.0),
        MouseScrollDelta::PixelDelta(p) => (p.x / scale / NOTCH * 120.0, p.y / scale / NOTCH * 120.0),
        _ => (0.0, 0.0),
    };
    if y != 0.0 {
        y
    } else {
        x
    }
}

/// Two fingers moved apart on a touchpad, by `delta` of what the picture was:
/// how far a wheel turns for that.
pub fn pinched(delta: f64) -> f64 {
    (1.0 + delta).max(0.01).ln() / WHEEL_STEP.ln() * 120.0
}

/// How far the wheel has turned since it was last told.
#[derive(Default)]
pub struct Turns(f64);

impl Turns {
    /// `more`, and what a whole number left over before.
    pub fn add(&mut self, more: f64) -> i32 {
        // (The other way round: what was left over is given up.)
        let all = if self.0 * more < 0.0 { more } else { self.0 + more };
        let whole = if all.is_finite() { all.trunc() } else { 0.0 };
        self.0 = if all.is_finite() { all - whole } else { 0.0 };
        whole as i32
    }
}

/// How soon after the first press, and how near it at 96 dpi, a second one is
/// a double click (Windows' own).
const SOON: Duration = Duration::from_millis(500);
const NEAR: i32 = 2;

/// The presses of the left button.
#[derive(Default)]
pub struct Clicks(Option<(Instant, (i32, i32))>);

impl Clicks {
    /// It went down at `at`: whether that is the second of a double click.
    pub fn press(&mut self, now: Instant, at: (i32, i32), dpi: u32) -> bool {
        let near = NEAR * dpi as i32 / 96;
        let second = self.0.is_some_and(|(t, p)| {
            now.saturating_duration_since(t) <= SOON && (at.0 - p.0).abs() <= near && (at.1 - p.1).abs() <= near
        });
        self.0 = (!second).then_some((now, at));
        second
    }

    /// Something else came between.
    pub fn forget(&mut self) {
        self.0 = None;
    }
}

/// The files of a list of URIs; what isn't a file of this PC's is left out.
pub fn files(uris: &[String]) -> Vec<PathBuf> {
    uris.iter().filter_map(|u| file(u.trim())).collect()
}

/// `file:///folder/a%20picture.jpg`, also with a host before the path (this
/// PC's name, or "localhost") or without the two strokes.
fn file(uri: &str) -> Option<PathBuf> {
    let (scheme, rest) = uri.split_at_checked(5)?;
    if !scheme.eq_ignore_ascii_case("file:") {
        return None;
    }
    let path = match rest.strip_prefix("//") {
        Some(r) => &r[r.find('/')?..],
        None => rest,
    };
    let mut bytes = Vec::with_capacity(path.len());
    let mut left = path.as_bytes();
    while let [b, rest @ ..] = left {
        let digits = rest.get(..2).filter(|_| *b == b'%').and_then(|d| std::str::from_utf8(d).ok());
        let coded = digits.filter(|d| d.bytes().all(|c| c.is_ascii_hexdigit())).and_then(|d| u8::from_str_radix(d, 16).ok());
        bytes.push(coded.unwrap_or(*b));
        left = if coded.is_some() { &rest[2..] } else { rest };
    }
    (bytes.starts_with(b"/") && !bytes.contains(&0)).then(|| PathBuf::from(OsString::from_vec(bytes)))
}

#[cfg(test)]
mod tests {
    use ::winit::dpi::PhysicalPosition;
    use ::winit::event::ElementState;
    use ::winit::keyboard::KeyLocation;

    use super::*;

    const NONE: ModifiersState = ModifiersState::empty();
    const CTRL: ModifiersState = if cfg!(target_os = "macos") { ModifiersState::META } else { ModifiersState::CONTROL };

    /// A key that types `text`; without Shift and the others it is `plain`.
    fn typing(text: &str, plain: &str, code: KeyCode) -> KeyEvent {
        KeyEvent {
            physical_key: PhysicalKey::Code(code),
            logical_key: Theirs::Character(text.into()),
            text: (!text.is_empty()).then(|| text.into()),
            location: KeyLocation::Standard,
            state: ElementState::Pressed,
            repeat: false,
            text_with_all_modifiers: None,
            key_without_modifiers: Theirs::Character(plain.into()),
        }
    }

    fn name(name: NamedKey, text: Option<&str>) -> KeyEvent {
        let key = Theirs::Named(name);
        KeyEvent { logical_key: key.clone(), key_without_modifiers: key, text: text.map(Into::into), ..typing("", "", KeyCode::Enter) }
    }

    fn all(event: &KeyEvent, state: ModifiersState) -> Vec<Key> {
        keys(event, state, mods(state).ctrl)
    }

    #[test]
    fn what_a_key_types() {
        for c in ['f', 'F', '0', '+', '\u{b2}', ' ', '\u{20ac}', '\u{44f}'] {
            assert_eq!(all(&typing(&c.to_string(), "x", KeyCode::KeyX), NONE), [Key::Char(c)]);
        }
        assert_eq!(all(&typing("F", "f", KeyCode::KeyF), ModifiersState::SHIFT), [Key::Char('F')]);
        // Two with one key: a dead key's sign and the letter that doesn't take it.
        assert_eq!(all(&typing("^x", "x", KeyCode::KeyX), NONE), [Key::Char('^'), Key::Char('x')]);
        // A dead key by itself types nothing yet, and neither does Shift.
        let dead = KeyEvent { logical_key: Theirs::Dead(Some('^')), ..typing("", "^", KeyCode::BracketLeft) };
        assert_eq!(all(&dead, NONE), []);
        assert_eq!(all(&name(NamedKey::Shift, None), ModifiersState::SHIFT), []);
        // Alt+F is a command, and none of ours.
        #[cfg(not(target_os = "macos"))]
        assert_eq!(all(&typing("f", "f", KeyCode::KeyF), ModifiersState::ALT), []);
    }

    #[test]
    fn the_named_keys_with_and_without_ctrl() {
        let same = [
            (NamedKey::Enter, Some("\r"), Key::Enter),
            (NamedKey::Escape, Some("\u{1b}"), Key::Escape),
            (NamedKey::Tab, Some("\t"), Key::Tab),
            (NamedKey::Backspace, Some("\u{8}"), Key::Backspace),
            (NamedKey::Delete, Some("\u{7f}"), Key::Delete),
            (NamedKey::ArrowLeft, None, Key::Left),
            (NamedKey::ArrowRight, None, Key::Right),
            (NamedKey::ArrowUp, None, Key::Up),
            (NamedKey::ArrowDown, None, Key::Down),
            (NamedKey::Home, None, Key::Home),
            (NamedKey::End, None, Key::End),
            (NamedKey::PageUp, None, Key::PageUp),
            (NamedKey::PageDown, None, Key::PageDown),
            (NamedKey::F11, None, Key::F11),
        ];
        for (theirs, text, ours) in same {
            for state in [NONE, CTRL, ModifiersState::SHIFT] {
                assert_eq!(all(&name(theirs, text), state), [ours], "{theirs:?} {state:?}");
            }
        }
        assert_eq!(all(&name(NamedKey::F5, None), NONE), []);
    }

    #[test]
    fn a_letter_with_ctrl_is_its_key() {
        // (what it would type, the key in the layout, its place, what it is)
        let cases = [
            ("s", "s", KeyCode::KeyS, Some('s')),
            ("S", "s", KeyCode::KeyS, Some('s')),
            // German: Z is where Y is in America.
            ("z", "z", KeyCode::KeyY, Some('z')),
            // Russian: the letter of its place.
            ("\u{44b}", "\u{44b}", KeyCode::KeyS, Some('s')),
            // French: the digit under the sign.
            ("&", "&", KeyCode::Digit1, Some('1')),
            ("+", "+", KeyCode::Equal, None),
            // The settings: the comma's own key, where there is one; Russian.
            (",", ",", KeyCode::Comma, Some(',')),
            (",", ",", KeyCode::KeyM, Some(',')),
            ("\u{431}", "\u{431}", KeyCode::Comma, Some(',')),
        ];
        for (text, plain, code, is) in cases {
            assert_eq!(all(&typing(text, plain, code), CTRL), is.map(Key::Char).into_iter().collect::<Vec<_>>(), "{text}");
        }
        assert_eq!(mods(CTRL | ModifiersState::SHIFT), Mods { shift: true, ctrl: true });
    }

    #[test]
    fn how_far_a_wheel_turned() {
        assert_eq!(turned(MouseScrollDelta::LineDelta(0.0, 1.0), 1.0), 120.0);
        assert_eq!(turned(MouseScrollDelta::LineDelta(0.0, -2.0), 2.0), -240.0);
        assert_eq!(turned(MouseScrollDelta::LineDelta(-1.0, 0.0), 1.0), -120.0);
        let pixels = |x, y| MouseScrollDelta::PixelDelta(PhysicalPosition::new(x, y));
        assert_eq!(turned(pixels(0.0, NOTCH), 1.0), 120.0);
        assert_eq!(turned(pixels(5.0, -NOTCH), 2.0), -60.0);
        assert_eq!(turned(pixels(NOTCH, 0.0), 1.0), 120.0);
        // Two fingers twice as far apart: the picture twice as large.
        assert!((WHEEL_STEP.powf(pinched(1.0) / 120.0) - 2.0).abs() < 1e-9);
        assert!(pinched(-0.2) < 0.0 && pinched(-5.0).is_finite());
        // Small steps add up, and turning back begins at once.
        let mut t = Turns::default();
        assert_eq!([0.4, 0.4, 0.4, 1.0].map(|d| t.add(d)), [0, 0, 1, 1]);
        assert_eq!([-0.5, -0.5, 240.0, f64::NAN, 0.5].map(|d| t.add(d)), [0, -1, 240, 0, 0]);
    }

    #[test]
    fn a_second_press_soon_and_near() {
        let t = Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        let mut c = Clicks::default();
        assert_eq!([c.press(t, (5, 5), 96), c.press(ms(300), (6, 4), 96)], [false, true]);
        // A third is a first again.
        assert!(!c.press(ms(400), (6, 4), 96) && c.press(ms(900), (6, 4), 96));
        // Too late, too far, or something between.
        assert!(!c.press(ms(2000), (6, 4), 96) && !c.press(ms(2501), (6, 4), 96));
        assert!(!c.press(ms(2600), (9, 4), 96) && c.press(ms(2700), (13, 4), 192));
        c.press(ms(3500), (1, 1), 96);
        c.forget();
        assert!(!c.press(ms(3600), (1, 1), 96));
    }

    #[test]
    fn the_files_of_a_drop() {
        let of = |uri: &str| files(&[uri.into()]).first().map(|p| p.to_string_lossy().into_owned());
        for (uri, path) in [
            ("file:///a/b.jpg", Some("/a/b.jpg")),
            ("file:///a%20b/%C3%BC%25.png\r\n", Some("/a b/\u{fc}%.png")),
            ("file://localhost/a.jpg", Some("/a.jpg")),
            ("FILE:/a.jpg", Some("/a.jpg")),
            ("file:///100%.jpg", Some("/100%.jpg")),
            ("file:///x%2", Some("/x%2")),
            ("file:///x%+1", Some("/x%+1")),
            ("file:///a%00b", None),
            ("file://host", None),
            ("file:a.jpg", None),
            ("https://example.org/a.jpg", None),
            ("# a comment", None),
            ("\u{fc}\u{fc}\u{fc}", None),
            ("", None),
        ] {
            assert_eq!(of(uri).as_deref(), path, "{uri}");
        }
        // A name that isn't UTF-8 stays what it is.
        use std::os::unix::ffi::OsStrExt;
        assert_eq!(files(&["file:///%FFx".into()])[0].as_os_str().as_bytes(), b"/\xffx");
        assert_eq!(files(&["file:///1".into(), "http://2".into(), "file:///3".into()]).len(), 2);
    }
}
