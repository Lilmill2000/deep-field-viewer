//! The kit as a whole, on a panel like 1.1.0's (`_build_panel`,
//! deep_field_viewer.py:1466-1690): its pixels against kept pictures, what
//! clicks and keys change, and that nothing stops it.
//!
//! The pictures (`tests/{name}.png`) are drawn with the box font, so they are the
//! same on every system. After a change that is meant to be seen,
//! `DFV_KEEP_SHOTS=1 cargo test viewer::ui` writes them anew; look at them
//! before they are committed.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;

use super::boxfont::BoxFont;
use super::paint::SystemFont;
use super::style::{Role, Style};
use super::{focus, layout, paint, style, Change, Control, Id, Letters, Node, Tree};
use crate::viewer::os::{Key, Mods, Pointer};
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::text::Align;

const NONE: Mods = Mods { shift: false, ctrl: false };
const SHIFT: Mods = Mods { shift: true, ctrl: false };

// The nodes the tests speak of.
const FILE: Id = 2;
const PIXELS: Id = 11;
const PRINT: Id = 12;
const FREE: Id = 13;
const SCREEN: Id = 21;
const SWAP: Id = 22;
const WIDTH: Id = 23;
const HEIGHT: Id = 24;
const PAGE_PRINT: std::ops::Range<Id> = 30..41;
const PAGE_FREE: std::ops::Range<Id> = 41..44;
const NOTE: Id = 46;
const CROP: Id = 50;
const LARGEST: Id = 51;
const CENTRE: Id = 52;
const ANGLE: Id = 53;
const LEVEL: Id = 54;
const THIRDS: Id = 55;
const SAFE: Id = 56;
const FORMAT: Id = 61;
const QUALITY: Id = 62;
const LOSSLESS: Id = 63;
const COLOUR: Id = 64;
const LINEAR: Id = 65;
const ABOUT: Id = 66;
const PREVIEW: Id = 71;
const EXPORT: Id = 72;
const CANCEL: Id = 73;
const PROGRESS: Id = 74;
const OPEN: Id = 75;
const FOLDER: Id = 76;

fn number(value: f64, min: f64, max: f64, decimals: u8, suffix: &'static str) -> Control {
    let text = format!("{value:.*}", decimals as usize);
    Control::Number { value, text, min, max, step: 1.0, decimals, suffix, wraps: false }
}

fn combo(items: &[&str], chosen: usize) -> Control {
    Control::Combo { items: items.iter().map(|s| s.to_string()).collect(), chosen: Some(chosen), text: String::new(), typed: false }
}

/// 1.1.0's panel with a picture open, on Resolution, the crop on: 45 controls
/// shown, and 13 more on the two pages that are not.
fn panel() -> Tree {
    let mut t = Tree::default();
    let mut other = 100;
    // A line: words, controls, and `None` for what pushes the rest to the right.
    let mut line = |t: &mut Tree, inside: usize, line: Vec<Option<(Id, Control, &str)>>| {
        for (k, n) in line.into_iter().enumerate() {
            let (id, control, words) = n.unwrap_or((0, Control::Label, ""));
            other += (id == 0) as Id;
            let id = if id == 0 { other } else { id };
            let grow = control == Control::Label && words.is_empty();
            t.nodes.push(Node { inside: Some(inside), beside: k > 0, grow, ..Node::new(id, control, words) });
        }
    };
    let group = |t: &mut Tree, id: Id, on: Option<bool>, words: &str| {
        t.nodes.push(Node::new(id, Control::Group { on }, words));
        t.nodes.len() - 1
    };
    let words = |s| Some((0, Control::Label, s));
    let button = |id, s| Some((id, Control::Button, s));
    let tick = |id, on, s| Some((id, Control::Tick { on }, s));
    let is = |id, control| Some((id, control, ""));

    let g = group(&mut t, 1, None, "Image");
    line(&mut t, g, vec![Some((FILE, Control::Label, "carina-nebula-complex.tif\n45,680 \u{d7} 28,406 px, 16-bit (shown and saved as 8-bit)\nsRGB IEC61966-2.1"))]);

    let g = group(&mut t, 10, None, "Output size");
    let radio = |id, on, s| Some((id, Control::Radio { on }, s));
    line(&mut t, g, vec![radio(PIXELS, true, "Resolution"), radio(PRINT, false, "Print"), radio(FREE, false, "Freeform"), None]);
    let screens = ["1920 x 1080  (Full HD)", "3840 x 2160  (4K UHD)", "5120 x 1440  (super ultrawide)", "Custom"];
    line(&mut t, g, vec![words("Screen"), is(SCREEN, combo(&screens, 1)), None, button(SWAP, "Swap W/H")]);
    line(&mut t, g, vec![words("Width"), is(WIDTH, number(3840.0, 1.0, 65535.0, 0, "")), words("Height"), is(HEIGHT, number(2160.0, 1.0, 65535.0, 0, "")), words("px"), None]);
    let page = t.nodes.len();
    line(&mut t, g, vec![Some((30, Control::Label, "Size")), is(31, combo(&["8 x 10", "24 x 36", "Custom"], 1)), Some((32, Control::Label, "")), button(33, "Swap W/H")]);
    let n = |id, v| is(id, number(v, 0.1, 500.0, 2, ""));
    line(&mut t, g, vec![Some((34, Control::Label, "Width")), n(35, 36.0), Some((36, Control::Label, "Height")), n(37, 24.0), Some((38, Control::Label, "in"))]);
    line(&mut t, g, vec![Some((39, Control::Label, "PPI")), is(40, combo(&["180", "300", "Native (no resampling)"], 1))]);
    line(&mut t, g, vec![Some((41, Control::Label, "Scale")), is(42, number(100.0, 1.0, 400.0, 0, " %")), Some((43, Control::Label, "of the box's own pixels"))]);
    for n in &mut t.nodes[page..] {
        n.shown = false;
    }
    line(&mut t, g, vec![Some((45, Control::Label, "Output: 3,840 \u{d7} 2,160 px (8.3 MP, 24 MB raw)"))]);
    line(&mut t, g, vec![Some((NOTE, Control::Label, "Scaled down 7.1\u{d7} from the source: full sharpness."))]);
    t.nodes.last_mut().unwrap().role = Role::Good;

    let g = group(&mut t, CROP, Some(true), "Crop");
    line(&mut t, g, vec![button(LARGEST, "Largest"), button(CENTRE, "Center")]);
    line(&mut t, g, vec![words("Angle"), is(ANGLE, number(13.0, -180.0, 180.0, 2, "\u{b0}")), words("(+ = clockwise)"), None, button(LEVEL, "Level")]);
    line(&mut t, g, vec![tick(THIRDS, true, "Thirds grid"), tick(SAFE, false, "Trim-safe line (\u{bc}\")"), None]);
    line(&mut t, g, vec![words("27,388 \u{d7} 15,406 source px, turned 13\u{b0}")]);
    line(&mut t, g, vec![words("Enlarged 1.4\u{d7}: a little soft.")]);
    t.nodes.last_mut().unwrap().role = Role::Warn;

    let g = group(&mut t, 60, None, "Output file");
    line(&mut t, g, vec![words("Format"), is(FORMAT, combo(&["JPEG", "PNG", "JPEG 2000 (lossless)"], 0))]);
    line(&mut t, g, vec![words("Quality"), is(QUALITY, number(90.0, 1.0, 100.0, 0, "")), tick(LOSSLESS, false, "Lossless"), None]);
    line(&mut t, g, vec![words("Small files that open everywhere. Each save loses a little, so keep the original.")]);
    t.nodes.last_mut().unwrap().role = Role::Dim;
    line(&mut t, g, vec![words("Colour"), is(COLOUR, combo(&["Auto (keep sRGB / Adobe RGB)", "Convert to sRGB"], 0))]);
    line(&mut t, g, vec![tick(LINEAR, false, "Linear-light shrinking"), button(ABOUT, "?"), None]);

    let g = group(&mut t, 70, None, "Export");
    line(&mut t, g, vec![button(PREVIEW, "Preview\u{2026}"), button(EXPORT, "Export\u{2026}"), button(CANCEL, "Cancel")]);
    line(&mut t, g, vec![is(PROGRESS, Control::Progress { percent: Some(40) })]);
    line(&mut t, g, vec![button(OPEN, "Open result"), button(FOLDER, "Show in folder")]);
    for id in [LARGEST, CENTRE, 40, FORMAT, COLOUR, PREVIEW, EXPORT, PROGRESS, OPEN, FOLDER] {
        t.node_mut(id).unwrap().grow = true;
    }
    for id in [CANCEL, OPEN, FOLDER] {
        t.node_mut(id).unwrap().enabled = false;
    }
    let seen = |shown: bool| t.nodes.iter().filter(|n| n.shown == shown && !(n.grow && n.words.is_empty() && n.control == Control::Label)).count();
    assert_eq!((seen(true), seen(false)), (45, 13));
    t
}

/// The column beside a picture: from under the toolbar down.
fn column(style: &Style, high: i32) -> Rect {
    Rect { x: style.px(40.0), y: style.px(31.0), w: style.px(357.0), h: high }
}

fn at(dpi: u32, text: f64) -> Style {
    Style { text, ..Style::dark(dpi) }
}

/// The box font and the system's (Linux and macOS have none until L2 and L3).
fn fonts(style: &Style) -> Vec<(&'static str, Box<dyn Letters>)> {
    let mut all: Vec<(&str, Box<dyn Letters>)> = vec![("boxes", Box::new(BoxFont::new(style)))];
    all.extend(SystemFont::new(style).map(|f| ("the system's", Box::new(f) as Box<dyn Letters>)));
    assert!(all.len() == 2 || !cfg!(windows));
    all
}

/// The panel laid out at 96 dpi with the box font.
fn placed(high: i32) -> Tree {
    let mut t = panel();
    let s = Style::dark(96);
    layout::place(&mut t, column(&s, high), &s, &BoxFont::new(&s));
    t
}

/// The middle of what is clicked of a node, on the screen.
fn middle(t: &Tree, id: Id) -> (i32, i32) {
    let r = t.scrolled(t.node(id).unwrap().hit);
    (r.x + r.w / 2, r.y + r.h / 2)
}

/// The pointer over what was placed at 96 dpi with the box font.
fn mouse(t: &mut Tree, what: Pointer, x: i32, y: i32) -> Vec<Change> {
    let s = Style::dark(96);
    focus::pointer(t, &s, &BoxFont::new(&s), what, x, y)
}

fn click(t: &mut Tree, id: Id) -> Vec<Change> {
    let (x, y) = middle(t, id);
    let mut out = mouse(t, Pointer::Press, x, y);
    out.extend(mouse(t, Pointer::Release, x, y));
    out.retain(|c| *c != Change::Look);
    out
}

fn press(t: &mut Tree, key: Key, mods: Mods) -> Vec<Change> {
    focus::key(t, key, mods, false, &|| None)
}

/// The key is still down, and the system sends it again.
fn held(t: &mut Tree, key: Key, mods: Mods) -> Vec<Change> {
    focus::key(t, key, mods, true, &|| None)
}

// ------------------------------------------------------------------ pixels

const EDGE: [u8; 3] = [255, 0, 255];

/// Draw `t`, laid out in `area`, into a window of its own with `EDGE` around the
/// column, which must stay as it is.
fn drawn(t: &Tree, area: Rect, style: &Style, letters: &mut dyn Letters) -> BackBuffer {
    let mut buf = BackBuffer::new(area.x + area.w + style.px(20.0), area.y + area.h + style.px(20.0)).unwrap();
    let (w, h) = (buf.w, buf.h);
    buf.fill(Rect { x: 0, y: 0, w, h }, EDGE);
    paint::draw(t, area, style, letters, &mut buf);
    let stride = buf.stride();
    for (i, p) in buf.pixels().chunks_exact(4).enumerate() {
        let (x, y) = ((i % (stride / 4)) as i32, (i / (stride / 4)) as i32);
        let inside = x >= area.x && x < area.x + area.w && y >= area.y && y < area.y + area.h;
        assert_eq!(p[..3] == EDGE, !inside, "({x}, {y})");
    }
    buf
}

fn read_png(file: &Path, (w, h): (usize, usize)) -> Option<Vec<u8>> {
    let data = std::fs::read(file).ok()?;
    let head = dfv_core::api::png_probe(&data).ok()?;
    if (head.width as usize, head.height as usize) != (w, h) {
        return None;
    }
    let mut rgb = vec![0; w * h * 3];
    let got = dfv_core::api::png_decode(&data, &mut rgb, w * 3, w as u32, h as u32, [0; 3], 1, 0, &AtomicI32::new(0), &mut |_, _| false);
    got.is_ok().then_some(rgb)
}

fn write_png(file: &Path, (w, h): (usize, usize), rgb: &[u8]) {
    let mut out = Vec::new();
    // (Filter 0, zlib at its hardest: the smallest for so few colours.)
    dfv_core::api::png_write(&mut out, rgb, w * 3, w as u32, h as u32, None, 0.0, 0, 2, 9, h as u32, 1, &AtomicI32::new(0)).unwrap();
    std::fs::write(file, out).unwrap();
}

/// The column's pixels of `buf`, against the picture kept as `name`.
fn compare(buf: &BackBuffer, area: Rect, name: &str) {
    let rgb: Vec<u8> = buf.copy_rect(area).chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
    let size = (area.w as usize, area.h as usize);
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("src/viewer/ui/tests/{name}.png"));
    if std::env::var_os("DFV_KEEP_SHOTS").is_some() {
        return write_png(&file, size, &rgb);
    }
    let kept = read_png(&file, size);
    let differ = kept.as_ref().map(|kept| rgb.chunks_exact(3).zip(kept.chunks_exact(3)).enumerate().filter(|(_, (a, b))| a != b).map(|(i, _)| (i % size.0, i / size.0)).collect::<Vec<_>>());
    if differ.as_ref().is_none_or(|d| !d.is_empty()) {
        let now = std::env::temp_dir().join(format!("dfv-ui-{name}.png"));
        write_png(&now, size, &rgb);
        panic!("{name}: {:?} px differ (None: no such picture of {size:?}), the first {:?}; now: {}", differ.as_ref().map(Vec::len), differ.as_ref().and_then(|d| d.first()), now.display());
    }
}

/// A line of each kind in every state: at rest, under the pointer, held, with
/// the keyboard, off; the pointer and the keyboard are moved along.
fn states(style: &Style, letters: &mut dyn Letters) -> (BackBuffer, Rect) {
    let kinds: [(Control, &str); 8] = [
        (Control::Button, "Center"),
        (Control::Tick { on: false }, "Thirds"),
        (Control::Tick { on: true }, "Thirds"),
        (Control::Radio { on: false }, "Print"),
        (Control::Radio { on: true }, "Print"),
        (Control::Label, "Words"),
        (Control::Progress { percent: Some(70) }, ""),
        (Control::Progress { percent: None }, ""),
    ];
    let mut area = Rect { x: 0, y: 0, w: style.px(110.0), h: 0 };
    let mut all = BackBuffer::new(1, 1).unwrap();
    for state in 0..5 {
        let mut t = Tree::default();
        for (k, (control, words)) in kinds.iter().enumerate() {
            t.nodes.push(Node { enabled: state != 4, ..Node::new(k as Id, control.clone(), words) });
        }
        t.nodes.push(Node { enabled: state != 4, ..Node::new(8, Control::Group { on: Some(true) }, "Crop") });
        t.nodes.push(Node { inside: Some(8), ..Node::new(9, Control::Label, "Inside") });
        area.x = state * area.w;
        layout::place(&mut t, area, style, letters);
        if state == 0 {
            area.h = t.height;
            all = BackBuffer::new(5 * area.w, area.h).unwrap();
        }
        layout::place(&mut t, area, style, letters);
        let one = drawn(&t, area, style, letters);
        all.fill(area, [0; 3]);
        // One node after the other is under the pointer, held and has the
        // keyboard: only its part of the picture is taken.
        let mut take = |from: &BackBuffer, r: Rect| {
            let (pix, stride) = (from.copy_rect(r), all.stride());
            for (y, row) in pix.chunks_exact(r.w as usize * 4).enumerate() {
                let to = (r.y as usize + y) * stride + r.x as usize * 4;
                all.pixels()[to..to + row.len()].copy_from_slice(row);
            }
        };
        take(&one, area);
        for i in 0..t.nodes.len() {
            let id = Some(t.nodes[i].id);
            (t.hot, t.active, t.focus) = match state {
                1 => (id, None, None),
                2 => (id, id, None),
                3 => (None, None, id),
                4 => (id, id, id),
                _ => (None, None, None),
            };
            let one = drawn(&t, area, style, letters);
            let r = t.nodes[i].hit;
            let around = style.px(3.0);
            take(&one, Rect { x: r.x - around, y: r.y, w: r.w + 2 * around, h: r.h });
        }
    }
    (all, Rect { x: 0, y: 0, w: 5 * area.w, h: area.h })
}

#[test]
fn the_panels_pixels() {
    for (dpi, text, name) in [(96, 1.0, "panel_96"), (144, 1.0, "panel_144"), (192, 1.0, "panel_192"), (96, 1.5, "panel_96_big_words"), (144, 1.5, "panel_144_big_words")] {
        let style = at(dpi, text);
        let mut letters = BoxFont::new(&style);
        let mut t = panel();
        layout::place(&mut t, column(&style, 1), &style, &letters);
        // As high as it is, so that all of it is seen.
        let area = column(&style, t.height);
        layout::place(&mut t, area, &style, &letters);
        t.focus = Some(LARGEST);
        compare(&drawn(&t, area, &style, &mut letters), area, name);
    }
}

#[test]
fn every_states_pixels() {
    for (dpi, text, name) in [(96, 1.0, "states_96"), (144, 1.0, "states_144"), (192, 1.0, "states_192"), (96, 1.5, "states_96_big_words")] {
        let style = at(dpi, text);
        let (buf, area) = states(&style, &mut BoxFont::new(&style));
        compare(&buf, area, name);
    }
}

/// Scrolled, half a line of words above the top: the same pixels as unscrolled,
/// moved, and nothing outside (`drawn` looks), with both fonts.
#[test]
fn scrolled_is_the_same_moved() {
    for (dpi, text) in [(96, 1.0), (144, 1.5)] {
        let style = at(dpi, text);
        for (_, mut letters) in fonts(&style) {
            let mut t = panel();
            layout::place(&mut t, column(&style, 1), &style, &*letters);
            let whole = column(&style, t.height);
            layout::place(&mut t, whole, &style, &*letters);
            let all = drawn(&t, whole, &style, &mut *letters);
            let low = column(&style, style.px(300.0));
            layout::place(&mut t, low, &style, &*letters);
            for scroll in (0..t.height).step_by(37) {
                t.scroll_to(scroll);
                let part = drawn(&t, low, &style, &mut *letters);
                let from = Rect { y: low.y + t.scroll, ..low };
                assert!(part.copy_rect(low) == all.copy_rect(from), "{dpi} dpi, scrolled {}", t.scroll);
            }
            assert_eq!(t.scroll, t.height - low.h);
        }
    }
}

/// Only the part that changed drawn again gives the same as all of it.
#[test]
fn a_part_can_be_drawn_alone() {
    let style = Style::dark(96);
    for (_, mut letters) in fonts(&style) {
        let mut t = panel();
        let area = column(&style, 900);
        layout::place(&mut t, area, &style, &*letters);
        let mut buf = drawn(&t, area, &style, &mut *letters);
        for id in [THIRDS, LEVEL, CROP, PIXELS, EXPORT] {
            (t.hot, t.active) = (Some(id), Some(id));
            let r = t.node(id).unwrap().hit;
            // (Cut through the words, and beyond the column too.)
            for part in [Rect { w: 30, h: 9, ..r }, Rect { x: r.x - 100, y: r.y - 1, w: 400, h: r.h + 2 }] {
                let part = crate::viewer::chrome::clip(part, area);
                paint::draw(&t, part, &style, &mut *letters, &mut buf);
            }
            assert!(buf.copy_rect(area) == drawn(&t, area, &style, &mut *letters).copy_rect(area), "{id}");
            (t.hot, t.active) = (None, None);
            paint::draw(&t, area, &style, &mut *letters, &mut buf);
        }
    }
}

/// When only the look of nodes changes, drawing `area_of` them gives the same as
/// drawing all: nothing of the keyboard's frame stays behind, and a node that is
/// smaller than its frame draws nothing beside itself.
#[test]
fn a_new_look_needs_only_its_own_area() {
    let mut d = Dice(77);
    let mut buf = BackBuffer::new(400, 420).unwrap();
    for round in 0..400 {
        let style = at(d.of(&[96, 144, 192]), d.of(&[1.0, 1.5]));
        let mut letters = BoxFont::new(&style);
        let mut t = if round < 40 { panel() } else { random_tree(&mut d) };
        let area = Rect { x: 11, y: 7, w: d.of(&[0, 21, 22, 60, 200, 357]), h: d.of(&[30, 400]) };
        layout::place(&mut t, area, &style, &letters);
        t.scroll_to(d.below(400) as i32);
        paint::draw(&t, area, &style, &mut letters, &mut buf);
        for _ in 0..6 {
            let mut one = |t: &Tree| (!t.nodes.is_empty()).then(|| t.nodes[d.below(t.nodes.len())].id);
            let new = (one(&t), one(&t), one(&t).filter(|_| round % 2 == 0));
            let changed = [t.focus, t.hot, t.active, new.0, new.1, new.2];
            (t.focus, t.hot, t.active) = new;
            // (By their names, which can come twice.)
            for i in (0..t.nodes.len()).filter(|&i| changed.contains(&Some(t.nodes[i].id))) {
                paint::draw(&t, paint::area_of(&t, i, &style), &style, &mut letters, &mut buf);
            }
            let after = buf.copy_rect(area);
            paint::draw(&t, area, &style, &mut letters, &mut buf);
            assert!(after == buf.copy_rect(area), "round {round}: {changed:?} in {t:?}");
        }
    }
    // The case that shows most often: from one tick to the next.
    let style = Style::dark(96);
    let t = placed(900);
    let (r, all) = (t.node(THIRDS).unwrap().rect, paint::area_of(&t, t.index(THIRDS).unwrap(), &style));
    assert_eq!(all, Rect { x: r.x - 3, w: r.w + 6, ..r });
}

/// Words too long for their button are cut at their end, not at both.
#[test]
fn a_cut_button_shows_how_it_begins() {
    let style = Style::dark(96);
    let mut letters = BoxFont::new(&style);
    let mut t = Tree { nodes: vec![Node::new(1, Control::Button, "Swap width and height")], ..Tree::default() };
    let first = |t: &mut Tree, letters: &mut BoxFont, w: i32| {
        let area = Rect { x: 0, y: 0, w: w + 20, h: 43 };
        layout::place(t, area, &style, letters);
        let buf = drawn(t, area, &style, letters);
        // Where the words begin and end on their lowest line.
        let line = buf.copy_rect(Rect { x: 10, y: 10 + 15, w, h: 1 });
        let on: Vec<usize> = line.chunks_exact(4).enumerate().filter(|(_, p)| [p[2], p[1], p[0]] == style.colour(Role::Text)).map(|(x, _)| x).collect();
        (on.first().copied(), on.last().copied())
    };
    assert_eq!(first(&mut t, &mut letters, 146), (Some(10), Some(134)));
    assert_eq!(first(&mut t, &mut letters, 145), (Some(10), Some(128)));
    assert_eq!(first(&mut t, &mut letters, 61), (Some(10), Some(44)));
    // No room for a letter, and none at all.
    assert_eq!(first(&mut t, &mut letters, 25), (None, None));
    assert_eq!(first(&mut t, &mut letters, 7), (None, None));
    // Smaller than the keyboard's frame is thick: a line of it, and nothing beside.
    t.focus = Some(1);
    let area = Rect { x: 0, y: 0, w: 1 + 20, h: 43 };
    layout::place(&mut t, area, &style, &letters);
    let row = drawn(&t, area, &style, &mut letters).copy_rect(Rect { y: 20, h: 1, ..area });
    let frame: Vec<usize> = (0..21).filter(|x| row[x * 4..x * 4 + 3] != row[..3]).collect();
    assert_eq!(frame, [10]);
}

/// Every word that is drawn, in every state, can be read on what is under it.
#[test]
fn words_can_be_read_where_they_are() {
    struct Reader(BoxFont, usize);
    impl Letters for Reader {
        fn width(&self, s: &str) -> i32 {
            self.0.width(s)
        }
        fn height(&self) -> i32 {
            self.0.height()
        }
        fn draw(&mut self, buf: &mut BackBuffer, r: Rect, s: &str, colour: [u8; 3], align: Align) {
            // (Not the button's edge, which is above and below them.)
            let line = Rect { y: r.y + (r.h - self.height()) / 2, h: self.height(), ..r };
            for p in buf.copy_rect(line).chunks_exact(4) {
                let under = [p[2], p[1], p[0]];
                assert!(style::contrast(under, colour) >= 4.5, "{s}: {colour:?} on {under:?}");
            }
            self.1 += 1;
            self.0.draw(buf, r, s, colour, align);
        }
    }
    let style = Style::dark(96);
    let mut reader = Reader(BoxFont::new(&style), 0);
    states(&style, &mut reader);
    let mut t = panel();
    let area = column(&style, 900);
    layout::place(&mut t, area, &style, &reader);
    drawn(&t, area, &style, &mut reader);
    t.node_mut(CROP).unwrap().control = Control::Group { on: Some(false) };
    drawn(&t, area, &style, &mut reader);
    assert!(reader.1 > 400, "{}", reader.1);
}

#[test]
fn the_states_look_different() {
    let style = Style::dark(96);
    let (buf, area) = states(&style, &mut BoxFont::new(&style));
    let mut t = Tree::default();
    for (k, c) in [Control::Button, Control::Tick { on: false }, Control::Tick { on: true }, Control::Radio { on: false }, Control::Radio { on: true }].into_iter().enumerate() {
        t.nodes.push(Node::new(k as Id, c, "Thirds"));
    }
    let one = Rect { w: area.w / 5, ..area };
    layout::place(&mut t, one, &style, &BoxFont::new(&style));
    for n in &t.nodes {
        let looks: Vec<Vec<u8>> = (0..5).map(|k| buf.copy_rect(Rect { x: k * one.w, y: n.rect.y, w: one.w, h: n.rect.h })).collect();
        for a in 0..5 {
            for b in 0..a {
                assert!(looks[a] != looks[b], "{:?}: {a} looks like {b}", n.control);
            }
        }
    }
}

// ------------------------------------------------------------------ layout

/// Every shown node within its group's frame, none over another, nothing cut.
fn check_places(t: &Tree, area: Rect, style: &Style, letters: &dyn Letters, what: &str) {
    let within = |a: Rect, b: Rect| a.x >= b.x && a.y >= b.y && a.x + a.w <= b.x + b.w && a.y + a.h <= b.y + b.h;
    let shown: Vec<usize> = (0..t.nodes.len()).filter(|&i| t.seen(i)).collect();
    let all = Rect { h: t.height, ..area };
    for &i in &shown {
        let n = &t.nodes[i];
        assert!(within(n.rect, t.group_of(i).map_or(all, |g| t.nodes[g].rect)), "{what}: {n:?}");
        assert!(within(n.hit, n.rect), "{what}: {n:?}");
        let lines = |before: i32| {
            let lines = layout::wrap(letters, &n.words, n.hit.w - before);
            (before + lines.iter().map(|l| letters.width(l)).max().unwrap(), lines.len() as i32 * letters.height())
        };
        let needs = match n.control {
            Control::Label | Control::Group { on: None } => lines(0),
            Control::Tick { .. } | Control::Radio { .. } | Control::Group { .. } => lines(layout::box_side(style, letters) + style.px(layout::TICK_GAP)),
            Control::Button => (letters.width(&n.words) + 2 * style.px(layout::BUTTON_PAD), letters.height() + 2 * style.line()),
            _ => (0, 0),
        };
        assert!(needs.0 <= n.hit.w && needs.1 <= n.hit.h, "{what}: {n:?} needs {needs:?}");
        for &k in shown.iter().filter(|&&k| k < i && t.group_of(i) == t.group_of(k)) {
            let (a, b) = (n.rect, t.nodes[k].rect);
            let apart = a.x >= b.x + b.w || b.x >= a.x + a.w || a.y >= b.y + b.h || b.y >= a.y + a.h;
            assert!(apart, "{what}: {:?} and {:?}", n, t.nodes[k]);
        }
    }
    for n in t.nodes.iter().filter(|n| !n.shown) {
        assert_eq!((n.rect, n.hit), Default::default());
    }
}

#[test]
fn everything_has_its_place() {
    for dpi in [96, 120, 144, 168, 192, 288] {
        for text in [1.0, 1.25, 1.5, 2.25] {
            let style = at(dpi, text);
            for (name, letters) in fonts(&style) {
                let mut t = panel();
                for page in [0..0, PAGE_PRINT, PAGE_FREE] {
                    for n in &mut t.nodes {
                        n.shown |= page.contains(&n.id);
                    }
                    let area = column(&style, 500);
                    layout::place(&mut t, area, &style, &*letters);
                    check_places(&t, area, &style, &*letters, &format!("{dpi} dpi, words {text}, {name} font"));
                }
            }
        }
    }
}

#[test]
fn a_line_is_shared_out() {
    let t = placed(900);
    let r = |id| t.node(id).unwrap().rect;
    // 357 wide: 10 around the column, a frame and 10 more in it.
    let (left, right) = (40 + 10 + 11, 40 + 357 - 10 - 11);
    assert_eq!(t.nodes[0].rect.x, 50);
    assert_eq!(t.nodes[0].rect.w, 337);
    // Two that grow are equally wide, to the pixel or one more.
    assert_eq!((r(LARGEST).x, r(CENTRE).x + r(CENTRE).w), (left, right));
    assert_eq!((r(LARGEST).w, r(CENTRE).w), (154, 155));
    assert_eq!(r(CENTRE).x, r(LARGEST).x + 154 + 6);
    // One that doesn't keeps its width and stands at the right.
    assert_eq!((r(CANCEL).w, r(CANCEL).x + r(CANCEL).w), (6 * 6 + 20, right));
    assert!(r(EXPORT).w - r(PREVIEW).w <= 1);
    // Words with nothing in them push what follows to the right.
    assert_eq!(r(LEVEL).x + r(LEVEL).w, right);
    assert_eq!(r(SWAP).x + r(SWAP).w, right);
    assert_eq!(r(ANGLE).y, r(LEVEL).y);
    // A field is wide enough for its longest number: "-180.00°".
    assert_eq!(r(ANGLE).w, 8 * 6 + 12 + 18);
    assert_eq!((r(FORMAT).x + r(FORMAT).w, r(COLOUR).x + r(COLOUR).w), (right, right));
    // The heights: a button's is the toolbar's, words are in its middle.
    assert_eq!((r(LEVEL).h, r(THIRDS).h, r(PROGRESS).h, r(NOTE).h), (23, 19, 12, 15));
    // (One of its three lines is too long.)
    assert_eq!(r(FILE).h, 4 * 15);
    // A button with one letter is square.
    assert_eq!((r(ABOUT).w, r(ABOUT).h), (26, 23));
}

#[test]
fn too_narrow_goes_on_below() {
    let style = Style::dark(96);
    let letters = BoxFont::new(&style);
    let mut t = Tree::default();
    let line = [(Control::Label, "Size"), (combo(&["A drop-down's long words"], 0), ""), (Control::Label, ""), (Control::Button, "Swap W/H")];
    for (k, (c, words)) in line.into_iter().enumerate() {
        t.nodes.push(Node { beside: k > 0, grow: k == 2, ..Node::new(k as Id, c, words) });
    }
    let mut at = |w: i32| {
        layout::place(&mut t, Rect { x: 0, y: 0, w: w + 20, h: 100 }, &style, &letters);
        check_places(&t, Rect { x: 0, y: 0, w: w + 20, h: 100 }, &style, &letters, &format!("{w} wide"));
        t.nodes.iter().map(|n| (n.rect.x - 10, n.rect.y - 10, n.rect.w)).collect::<Vec<_>>()
    };
    // Room for all: the button at the right.
    assert_eq!(at(400), [(0, 4, 24), (30, 0, 174), (210, 4, 122), (332, 0, 68)]);
    // Less: the drop-down narrows, to 80.
    assert_eq!(at(200), [(0, 4, 24), (30, 0, 96), (132, 4, 0), (132, 0, 68)]);
    // Still less: the button goes below, still at the right.
    assert_eq!(at(150), [(0, 4, 24), (30, 0, 120), (0, 33, 82), (82, 29, 68)]);
    // Words go with what they stand before.
    assert_eq!(at(100), [(0, 0, 24), (0, 21, 100), (0, 54, 32), (32, 50, 68)]);
}

/// What pushes a control to the right has no line for itself when the control
/// needs all of one.
#[test]
fn no_line_is_empty() {
    let style = Style::dark(96);
    let letters = BoxFont::new(&style);
    let long = "Swap the width and the height of the box";
    let label = (Control::Label, "Name");
    let push = (Control::Label, "");
    let button = |words| (Control::Button, words);
    let at = |line: &[(Control, &'static str)], w: i32| {
        let nodes = line.iter().enumerate().map(|(k, (c, words))| Node { beside: k > 0, grow: words.is_empty(), ..Node::new(k as Id, c.clone(), words) });
        let mut t = Tree { nodes: nodes.collect(), ..Tree::default() };
        layout::place(&mut t, Rect { x: 0, y: 0, w: w + 20, h: 100 }, &style, &letters);
        (t.nodes.iter().map(|n| (n.rect.x - 10, n.rect.y - 10, n.rect.w)).collect::<Vec<_>>(), t.height - 20)
    };
    // 40 letters and what is around them are 260: right under the word.
    assert_eq!(at(&[label.clone(), push.clone(), button(long)], 259), (vec![(0, 0, 24), (0, 25, 0), (0, 21, 259)], 15 + 6 + 23));
    assert_eq!(at(&[label.clone(), push.clone(), push.clone(), button(long)], 100).1, 15 + 6 + 23);
    assert_eq!(at(&[push.clone(), push.clone(), button(long)], 100).1, 23);
    // A control that goes below leaves what pushed it with the word, not alone.
    let field = Control::Slider { value: 0, min: 0, max: 9 };
    assert_eq!(at(&[push.clone(), label, (field, "Zoom")], 70), (vec![(0, 0, 46), (46, 0, 24), (0, 21, 70)], 15 + 6 + 23));
    // By itself it is a line of words with none in it, as an empty label is.
    assert_eq!(at(&[push], 100), (vec![(0, 0, 100)], 15));
}

#[test]
fn what_gives_way_on_a_line() {
    let style = Style::dark(96);
    let letters = BoxFont::new(&style);
    let at = |first: Node, w: i32| {
        let mut t = Tree { nodes: vec![first, Node { beside: true, ..Node::new(9, Control::Button, "OK") }], ..Tree::default() };
        layout::place(&mut t, Rect { x: 0, y: 0, w: w + 20, h: 100 }, &style, &letters);
        [0, 1].map(|i| t.nodes[i].rect).map(|r| (r.x - 10, r.y - 10, r.w, r.h))
    };
    // A slider, 120 wide, down to 60; then the button goes below.
    let slider = || Node::new(1, Control::Slider { value: 0, min: 0, max: 9 }, "Zoom");
    assert_eq!(at(slider(), 200), [(0, 0, 120, 23), (126, 0, 32, 23)]);
    assert_eq!(at(slider(), 98), [(0, 0, 60, 23), (66, 0, 32, 23)]);
    assert_eq!(at(slider(), 97), [(0, 0, 97, 23), (0, 29, 32, 23)]);
    // Words that grow take the room there is, and wrap down to the longest word.
    let words = || Node { grow: true, ..Node::new(1, Control::Label, "one two three") };
    assert_eq!(at(words(), 200), [(0, 4, 162, 15), (168, 0, 32, 23)]);
    assert_eq!(at(words(), 90), [(0, 0, 52, 30), (58, 3, 32, 23)]);
    assert_eq!(at(words(), 68), [(0, 0, 30, 45), (36, 11, 32, 23)]);
    assert_eq!(at(words(), 67), [(0, 0, 67, 30), (0, 36, 32, 23)]);
    // A group has its lines for itself, and what says it is beside one too.
    let group = || Node::new(1, Control::Group { on: None }, "Crop");
    assert_eq!(at(group(), 200), [(0, 0, 200, 39), (0, 49, 32, 23)]);
    let mut t = Tree { nodes: vec![Node::new(9, Control::Button, "OK"), Node { beside: true, ..group() }], ..Tree::default() };
    layout::place(&mut t, Rect { x: 0, y: 0, w: 220, h: 100 }, &style, &letters);
    assert_eq!([0, 1].map(|i| t.nodes[i].rect), [Rect { x: 10, y: 10, w: 32, h: 23 }, Rect { x: 10, y: 43, w: 200, h: 39 }]);
}

/// The text size reaches the system's font.
#[test]
fn big_words_are_big() {
    let of = |text| SystemFont::new(&at(96, text)).map(|f| (f.height(), f.width("Output: 3,840 \u{d7} 2,160 px")));
    let (Some(usual), Some(big)) = (of(1.0), of(1.5)) else { return assert!(!cfg!(windows)) };
    // (Whole pixels and hinting: Segoe UI is 15 high, then 25.)
    for (a, b) in [(usual.0, big.0), (usual.1, big.1)] {
        assert!((1.4..1.7).contains(&(b as f64 / a as f64)), "{usual:?}, {big:?}");
    }
}

#[test]
fn words_wrap() {
    let f = BoxFont { dpi: 96 };
    let wrap = |s: &'static str, letters: i32| layout::wrap(&f, s, letters * 6);
    assert_eq!(wrap("one two three", 13), ["one two three"]);
    assert_eq!(wrap("one two three", 12), ["one two", "three"]);
    assert_eq!(wrap("one two three", 7), ["one two", "three"]);
    assert_eq!(wrap("one two three", 6), ["one", "two", "three"]);
    // A name too long for a line is broken where the line ends.
    assert_eq!(wrap("a very_long_name.tif", 8), ["a", "very_lon", "g_name.t", "if"]);
    assert_eq!(wrap("one\n\ntwo", 9), ["one", "", "two"]);
    assert_eq!(wrap("", 9), [""]);
    assert_eq!(wrap("  one two  ", 5), ["  one", "two  "]);
    assert_eq!(wrap("  one two  ", 4), ["", "one", "two"]);
    assert_eq!(wrap("\u{e9}\u{1f30c}\u{e9}", 1), ["\u{e9}", "\u{1f30c}", "\u{e9}"]);
    // No room at all: as it is, and it ends.
    assert_eq!(wrap("one two", 0), ["one two"]);
    assert_eq!(layout::wrap(&f, "abc", 2), ["a", "b", "c"]);
}

// ------------------------------------------------------------------ clicks and keys

#[test]
fn clicks_change_values() {
    let mut t = placed(900);
    assert_eq!(click(&mut t, LARGEST), [Change::Pressed(LARGEST)]);
    assert_eq!(t.focus, Some(LARGEST));
    assert_eq!(click(&mut t, THIRDS), [Change::Ticked(THIRDS, false)]);
    assert_eq!(t.node(THIRDS).unwrap().control, Control::Tick { on: false });
    assert_eq!(click(&mut t, THIRDS), [Change::Ticked(THIRDS, true)]);
    // A radio turns the others off; one that is on stays on.
    assert_eq!(click(&mut t, FREE), [Change::Ticked(FREE, true)]);
    let on = |t: &Tree| [PIXELS, PRINT, FREE].map(|id| t.node(id).unwrap().control == Control::Radio { on: true });
    assert_eq!(on(&t), [false, false, true]);
    assert_eq!(click(&mut t, FREE), []);
    assert_eq!(on(&t), [false, false, true]);
    // The second press of a double click counts too.
    let (x, y) = middle(&t, LEVEL);
    let what = [Pointer::Press, Pointer::Release, Pointer::DoubleClick, Pointer::Release];
    let all: Vec<Change> = what.iter().flat_map(|&w| mouse(&mut t, w, x, y)).filter(|c| *c != Change::Look).collect();
    assert_eq!(all, [Change::Pressed(LEVEL), Change::Pressed(LEVEL)]);
    // Off, or only words: nothing, and the keyboard goes.
    assert_eq!(click(&mut t, CANCEL), []);
    assert_eq!((t.focus, t.active, t.hot), (None, None, Some(CANCEL)));
    assert_eq!(click(&mut t, FILE), []);
}

#[test]
fn a_press_counts_where_it_was_made() {
    let mut t = placed(900);
    let (a, b) = (middle(&t, LARGEST), middle(&t, CENTRE));
    // Down on one and up on the other, or beside the panel: nothing.
    for to in [b, (0, 0), (-5000, 70000)] {
        assert_eq!(mouse(&mut t, Pointer::Press, a.0, a.1), [Change::Look]);
        assert_eq!(t.active, Some(LARGEST));
        assert_eq!(mouse(&mut t, Pointer::Move, to.0, to.1), [Change::Look]);
        assert!(!paint::Look::of(&t, t.index(LARGEST).unwrap()).held);
        assert!(!paint::Look::of(&t, t.index(CENTRE).unwrap()).hot, "another is held");
        assert_eq!(mouse(&mut t, Pointer::Release, to.0, to.1), [Change::Look]);
        assert_eq!(t.active, None);
    }
    // Away and back: it counts.
    mouse(&mut t, Pointer::Press, a.0, a.1);
    mouse(&mut t, Pointer::Move, b.0, b.1);
    assert_eq!(mouse(&mut t, Pointer::Move, a.0, a.1), [Change::Look]);
    assert!(paint::Look::of(&t, t.index(LARGEST).unwrap()).held);
    assert_eq!(mouse(&mut t, Pointer::Release, a.0, a.1), [Change::Pressed(LARGEST)]);
    // Up without a press here: nothing.
    assert_eq!(mouse(&mut t, Pointer::Release, a.0, a.1), []);
    // Switched off while it is held, or the mouse taken away: nothing.
    mouse(&mut t, Pointer::Press, a.0, a.1);
    t.node_mut(LARGEST).unwrap().enabled = false;
    assert_eq!(mouse(&mut t, Pointer::Release, a.0, a.1), []);
    t.node_mut(LARGEST).unwrap().enabled = true;
    mouse(&mut t, Pointer::Press, a.0, a.1);
    assert_eq!(focus::cancel(&mut t), [Change::Look]);
    assert_eq!(mouse(&mut t, Pointer::Release, a.0, a.1), [Change::Look], "only under the pointer again");
    assert_eq!((focus::cancel(&mut t), t.hot), (vec![], Some(LARGEST)), "as after every click");
    // Moving over words changes nothing; onto a button and off again does.
    let f = middle(&t, FILE);
    assert_eq!(mouse(&mut t, Pointer::Move, f.0, f.1), [Change::Look]);
    assert_eq!(mouse(&mut t, Pointer::Move, f.0 + 1, f.1), []);
}

#[test]
fn a_groups_tick_switches_what_is_inside() {
    let mut t = placed(900);
    let inside = [LARGEST, CENTRE, LEVEL, THIRDS, SAFE];
    assert_eq!(click(&mut t, CROP), [Change::Ticked(CROP, false)]);
    for id in inside {
        assert_eq!(click(&mut t, id), [], "{id}");
        assert!(!paint::Look::of(&t, t.index(id).unwrap()).on);
        assert!(t.node(id).unwrap().enabled, "its own switch is as it was");
    }
    assert_eq!(click(&mut t, PREVIEW), [Change::Pressed(PREVIEW)], "outside it nothing changes");
    assert_eq!(click(&mut t, CROP), [Change::Ticked(CROP, true)]);
    assert_eq!(click(&mut t, LEVEL), [Change::Pressed(LEVEL)]);
    // Only its tick and its words are clicked, not the room beside them or in its frame.
    let g = t.node(CROP).unwrap();
    let (r, hit) = (g.rect, g.hit);
    assert_eq!(hit.w, 13 + 6 + 4 * 6);
    assert_eq!(focus::at(&t, hit.x + hit.w - 1, hit.y), Some(CROP));
    assert_eq!(focus::at(&t, hit.x + hit.w, hit.y), None);
    assert_eq!(focus::at(&t, r.x + 3, r.y + r.h - 3), None);
    // Off by itself, it takes what is inside with it.
    t.node_mut(CROP).unwrap().enabled = false;
    assert!(inside.iter().all(|&id| click(&mut t, id).is_empty()));
    assert_eq!(click(&mut t, CROP), []);
}

#[test]
fn a_group_in_a_group() {
    let style = Style::dark(96);
    let letters = BoxFont::new(&style);
    let group = |on| Control::Group { on: Some(on) };
    let mut t = Tree::default();
    t.nodes.push(Node::new(1, group(true), "Outer"));
    t.nodes.push(Node { inside: Some(0), ..Node::new(2, group(true), "Inner") });
    t.nodes.push(Node { inside: Some(1), ..Node::new(3, Control::Button, "OK") });
    // One that says it is in itself, or in what is no group, stands by itself.
    t.nodes.push(Node { inside: Some(3), ..Node::new(4, Control::Button, "OK") });
    t.nodes.push(Node { inside: Some(2), ..Node::new(5, Control::Button, "OK") });
    let area = Rect { x: 0, y: 0, w: 200, h: 300 };
    layout::place(&mut t, area, &style, &letters);
    check_places(&t, area, &style, &letters, "groups");
    let r = |t: &Tree, id| t.node(id).unwrap().rect;
    // 19 of words, 10 to what is inside; 11 at the sides.
    assert_eq!(r(&t, 1), Rect { x: 10, y: 10, w: 180, h: 3 * 10 + 2 * 19 + 23 + 10 });
    assert_eq!(r(&t, 2), Rect { x: 21, y: 39, w: 158, h: 19 + 10 + 23 + 10 });
    assert_eq!(r(&t, 3), Rect { x: 32, y: 68, w: 32, h: 23 });
    // 10 behind a group, 6 behind a line.
    assert_eq!(r(&t, 4), Rect { x: 10, y: 111 + 10, w: 32, h: 23 });
    assert_eq!(r(&t, 5), Rect { x: 10, y: 121 + 23 + 6, w: 32, h: 23 });
    assert_eq!(click(&mut t, 3), [Change::Pressed(3)]);
    t.nodes[0].control = group(false);
    assert_eq!((click(&mut t, 3), click(&mut t, 2)), (vec![], vec![]), "off with the outer one");
    (t.nodes[0].control, t.nodes[1].shown) = (group(true), false);
    layout::place(&mut t, area, &style, &letters);
    assert_eq!((r(&t, 2), r(&t, 3), r(&t, 1).h), (Rect::default(), Rect::default(), 19 + 10 + 10));
}

#[test]
fn radios_of_two_groups_are_apart() {
    let mut t = Tree::default();
    let radio = |on| Control::Radio { on };
    t.nodes.push(Node::new(1, Control::Group { on: None }, "Group"));
    t.nodes.push(Node { inside: Some(0), ..Node::new(2, radio(true), "A") });
    t.nodes.push(Node { inside: Some(0), ..Node::new(3, radio(false), "B") });
    t.nodes.push(Node::new(4, radio(true), "C"));
    t.nodes.push(Node::new(5, radio(false), "D"));
    let style = Style::dark(96);
    layout::place(&mut t, column(&style, 300), &style, &BoxFont::new(&style));
    assert_eq!(tabbed(&mut t, NONE), [2, 4]);
    assert_eq!(click(&mut t, 3), [Change::Ticked(3, true)]);
    let on: Vec<Id> = t.nodes.iter().filter(|n| n.control == radio(true)).map(|n| n.id).collect();
    assert_eq!(on, [3, 4]);
    assert_eq!(press(&mut t, Key::Right, NONE), [Change::Ticked(2, true)], "round within its group");
}

/// What is scrolled is clicked where it is seen, and what is hidden is gone at
/// once, before the next layout.
#[test]
fn only_what_is_seen_is_clicked() {
    let mut t = placed(150);
    assert!(t.scroll_to(t.node(LEVEL).unwrap().rect.y - 31 - 40));
    assert_eq!(click(&mut t, LEVEL), [Change::Pressed(LEVEL)]);
    // Half of it is above the column's top, where the toolbar is.
    t.scroll_to(t.scroll + 40 + 10);
    let r = t.scrolled(t.node(LEVEL).unwrap().rect);
    assert_eq!((r.y, t.view.y), (21, 31));
    assert_eq!((focus::at(&t, r.x + 5, 30), focus::at(&t, r.x + 5, 31)), (None, Some(LEVEL)));
    // Of two in one place the one drawn on top.
    let hit = t.node(LEVEL).unwrap().hit;
    t.node_mut(THIRDS).unwrap().hit = hit;
    assert_eq!(focus::at(&t, r.x + 5, 31), Some(THIRDS));

    let mut t = placed(900);
    let style = Style::dark(96);
    let area = column(&style, 900);
    let r = t.node(LEVEL).unwrap().rect;
    let window = |t: &Tree| drawn(t, area, &style, &mut BoxFont::new(&style)).copy_rect(r).chunks_exact(4).all(|p| p[..3] == [40, 37, 37]);
    assert!(!window(&t));
    for id in [LEVEL, CROP] {
        t.node_mut(id).unwrap().shown = false;
        assert!(window(&t) && click(&mut t, LEVEL).is_empty() && t.hot.is_none(), "{id}");
        t.node_mut(id).unwrap().shown = true;
        assert_eq!(click(&mut t, LEVEL), [Change::Pressed(LEVEL)]);
    }
    // More than all is all.
    let bar = |t: &mut Tree, percent| {
        t.node_mut(PROGRESS).unwrap().control = Control::Progress { percent: Some(percent) };
        drawn(t, area, &style, &mut BoxFont::new(&style)).copy_rect(area)
    };
    assert!(bar(&mut t, 100) == bar(&mut t, 255) && bar(&mut t, 100) != bar(&mut t, 99));
}

/// The nodes the Tab key goes to from the start, once round.
fn tabbed(t: &mut Tree, mods: Mods) -> Vec<Id> {
    t.focus = None;
    let mut out = Vec::new();
    loop {
        assert_eq!(press(t, Key::Tab, mods), [Change::Look]);
        let id = t.focus.unwrap();
        // Seen whole.
        let r = t.scrolled(t.node(id).unwrap().hit);
        assert!(r.y >= t.view.y && r.y + r.h <= t.view.y + t.view.h, "{id}: {r:?}");
        if out.first() == Some(&id) {
            return out;
        }
        out.push(id);
    }
}

#[test]
fn the_tab_key_goes_through_in_order() {
    let mut t = placed(150);
    let all = [PIXELS, SCREEN, SWAP, WIDTH, HEIGHT, CROP, LARGEST, CENTRE, ANGLE, LEVEL, THIRDS, SAFE, FORMAT, QUALITY, LOSSLESS, COLOUR, LINEAR, ABOUT, PREVIEW, EXPORT];
    assert_eq!(tabbed(&mut t, NONE), all);
    let mut back = all.to_vec();
    back.reverse();
    assert_eq!(tabbed(&mut t, SHIFT), back);
    // Unticked, nothing inside the group is a stop; off or hidden ones never are.
    t.node_mut(CROP).unwrap().control = Control::Group { on: Some(false) };
    t.node_mut(EXPORT).unwrap().enabled = false;
    t.node_mut(ABOUT).unwrap().shown = false;
    let left: Vec<Id> = all.iter().copied().filter(|id| ![LARGEST, CENTRE, ANGLE, LEVEL, THIRDS, SAFE, EXPORT, ABOUT].contains(id)).collect();
    assert_eq!(tabbed(&mut t, NONE), left);
    // The node with the keyboard is switched off: it goes on from there.
    t.focus = Some(LINEAR);
    t.node_mut(LINEAR).unwrap().enabled = false;
    assert_eq!(press(&mut t, Key::Char(' '), NONE), []);
    press(&mut t, Key::Tab, NONE);
    assert_eq!(t.focus, Some(PREVIEW));
    // Nothing to go to: the key is the viewer's.
    for n in &mut t.nodes {
        n.enabled = false;
    }
    assert_eq!(press(&mut t, Key::Tab, NONE), []);
    assert_eq!(t.focus, None);
}

#[test]
fn keys_press_and_choose() {
    for key in [Key::Char(' '), Key::Enter] {
        let mut t = placed(300);
        let mut on = |id: Id| {
            t.focus = Some(id);
            press(&mut t, key, NONE)
        };
        assert_eq!(on(LEVEL), [Change::Pressed(LEVEL)]);
        assert_eq!(on(SAFE), [Change::Ticked(SAFE, true)]);
        assert_eq!(on(SAFE), [Change::Ticked(SAFE, false)]);
        assert_eq!(on(PIXELS), [Change::Look], "on already");
        assert_eq!(on(PRINT), [Change::Ticked(PRINT, true)]);
        assert_eq!(on(CROP), [Change::Ticked(CROP, false)]);
        assert_eq!(on(LEVEL), [], "its group is unticked");
        assert_eq!(on(CROP), [Change::Ticked(CROP, true)]);
        assert_eq!((on(FILE), on(CANCEL), on(33), on(9999)), (vec![], vec![], vec![], vec![]));
    }
    let mut t = placed(300);
    // The arrows go through the radios, round, past one that is off.
    t.focus = Some(PIXELS);
    assert_eq!(press(&mut t, Key::Right, NONE), [Change::Ticked(PRINT, true)]);
    assert_eq!(press(&mut t, Key::Down, NONE), [Change::Ticked(FREE, true)]);
    assert_eq!(press(&mut t, Key::Right, NONE), [Change::Ticked(PIXELS, true)]);
    assert_eq!(press(&mut t, Key::Left, NONE), [Change::Ticked(FREE, true)]);
    t.node_mut(PRINT).unwrap().enabled = false;
    assert_eq!(press(&mut t, Key::Up, NONE), [Change::Ticked(PIXELS, true)]);
    assert_eq!(t.focus, Some(PIXELS));
    // The only one that is on: it stays, and the key is taken.
    t.node_mut(FREE).unwrap().shown = false;
    assert_eq!(press(&mut t, Key::Right, NONE), [Change::Look]);
    // Elsewhere the arrows and every other key are the viewer's.
    t.focus = Some(LEVEL);
    for key in [Key::Right, Key::PageDown, Key::Escape, Key::Char('f'), Key::F11, Key::Home] {
        assert_eq!(press(&mut t, key, NONE), []);
    }
    assert_eq!(press(&mut t, Key::Char(' '), Mods { ctrl: true, shift: false }), []);
    assert_eq!(press(&mut t, Key::Tab, Mods { ctrl: true, shift: false }), []);
    // With no keyboard here, all of them.
    assert_eq!(focus::leave(&mut t), [Change::Look]);
    assert_eq!(press(&mut t, Key::Enter, NONE), []);
    assert_eq!(focus::leave(&mut t), []);
}

/// Held down, a key comes again and again: Space and Enter count once (as Space
/// does in 1.1.0), what goes a step further goes on.
#[test]
fn a_key_held_acts_once() {
    for key in [Key::Char(' '), Key::Enter] {
        let mut t = placed(900);
        for (id, change) in [(SAFE, Change::Ticked(SAFE, true)), (CROP, Change::Ticked(CROP, false)), (EXPORT, Change::Pressed(EXPORT)), (PRINT, Change::Ticked(PRINT, true))] {
            t.focus = Some(id);
            assert_eq!(press(&mut t, key, NONE), [change]);
            for _ in 0..4 {
                assert_eq!(held(&mut t, key, NONE), [Change::Look], "taken: the viewer does nothing with it either");
            }
        }
        assert_eq!(t.node(SAFE).unwrap().control, Control::Tick { on: true });
        // It went down elsewhere: with the keyboard here now it still does nothing.
        t.focus = Some(LOSSLESS);
        assert_eq!(held(&mut t, key, NONE), [Change::Look]);
        // A new press counts, and what is off still isn't there.
        assert_eq!(press(&mut t, key, NONE), [Change::Ticked(LOSSLESS, true)]);
        t.focus = Some(CANCEL);
        assert_eq!(held(&mut t, key, NONE), []);
        t.focus = Some(LOSSLESS);
        assert_eq!(held(&mut t, key, Mods { ctrl: true, shift: false }), []);
    }
    let mut t = placed(900);
    t.focus = Some(PIXELS);
    assert_eq!(held(&mut t, Key::Right, NONE), [Change::Ticked(PRINT, true)]);
    assert_eq!(held(&mut t, Key::Right, NONE), [Change::Ticked(FREE, true)]);
    for id in [SCREEN, SWAP, WIDTH] {
        assert_eq!((held(&mut t, Key::Tab, NONE), t.focus), (vec![Change::Look], Some(id)));
    }
}

/// `Tree::caret` is a place in the text of the node with the keyboard: with
/// another node it is never behind the end of that one's text.
#[test]
fn the_caret_starts_anew_with_the_keyboard() {
    let mut t = placed(900);
    for id in [WIDTH, HEIGHT, QUALITY] {
        t.node_mut(id).unwrap().control = number(9.0, 1.0, 99999.0, 0, "");
    }
    let mut from = |id: Id, go: &dyn Fn(&mut Tree)| {
        // (As it was in a longer text.)
        (t.focus, t.caret) = (Some(id), (5, 6));
        go(&mut t);
        assert!(text(&t).get(..t.caret.0.max(t.caret.1)).is_some(), "{:?} in {:?}", t.caret, text(&t));
        t.focus
    };
    assert_eq!(from(ANGLE, &|t| drop(click(t, QUALITY))), Some(QUALITY));
    assert_eq!(from(WIDTH, &|t| drop(press(t, Key::Tab, NONE))), Some(HEIGHT));
    assert_eq!(from(HEIGHT, &|t| drop(press(t, Key::Tab, SHIFT))), Some(WIDTH));
    assert_eq!(from(ANGLE, &|t| drop(click(t, FILE))), None);
    assert_eq!(from(ANGLE, &|t| drop(focus::leave(t))), None);
    assert_eq!(from(PIXELS, &|t| drop(press(t, Key::Right, NONE))), Some(PRINT));
}

/// With no node to go on from, the Tab key begins at the first, back at the last.
#[test]
fn the_tab_key_begins_at_an_end() {
    let mut t = Tree { nodes: (1..=3).map(|id| Node::new(id, Control::Button, "OK")).collect(), ..Tree::default() };
    let style = Style::dark(96);
    layout::place(&mut t, column(&style, 300), &style, &BoxFont::new(&style));
    assert_eq!((tabbed(&mut t, NONE), tabbed(&mut t, SHIFT)), (vec![1, 2, 3], vec![3, 2, 1]));
    // The node it was at is gone.
    t.focus = Some(99);
    press(&mut t, Key::Tab, NONE);
    assert_eq!(t.focus, Some(1));
}

/// A key does something to a node that was scrolled away: it comes into view,
/// with half its height around it.
#[test]
fn what_a_key_changes_is_seen() {
    let mut t = placed(150);
    let r = t.node(SAFE).unwrap().hit;
    for (away, y) in [(0, 31 + 150 - r.h - r.h / 2), (i32::MAX, 31 + r.h / 2)] {
        (t.focus, t.hot) = (Some(SAFE), Some(EXPORT));
        t.scroll_to(away);
        assert_ne!(press(&mut t, Key::Char(' '), NONE), []);
        // (What the pointer is on now, its next move says.)
        assert_eq!((t.scrolled(r).y, t.hot), (y, None));
        t.hot = Some(EXPORT);
        assert_ne!(press(&mut t, Key::Char(' '), NONE), []);
        assert_eq!((t.scrolled(r).y, t.hot), (y, Some(EXPORT)), "seen already: nothing moves");
        // A key that means nothing to it doesn't scroll.
        t.scroll_to(away);
        assert_eq!(press(&mut t, Key::Home, NONE), []);
        assert_ne!(t.scrolled(r).y, y);
    }
    // In a view too low for the room, then for the node: its top is there.
    for high in [r.h + 6, r.h, r.h - 4, 3, 0] {
        t.view.h = high;
        for away in [0, i32::MAX] {
            t.scroll_to(away);
            press(&mut t, Key::Char(' '), NONE);
            assert_eq!(t.scrolled(r).y, 31 + (high - r.h).max(0) / 2, "{high} high");
        }
    }
}

#[test]
fn an_empty_tree() {
    let style = Style::dark(96);
    let mut letters = BoxFont::new(&style);
    let mut t = Tree::default();
    for area in [Rect::default(), Rect { x: 5, y: 5, w: 100, h: 50 }, Rect { x: 0, y: 0, w: -9, h: -9 }] {
        layout::place(&mut t, area, &style, &letters);
        for what in [Pointer::Press, Pointer::Move, Pointer::DoubleClick, Pointer::Release] {
            assert_eq!(mouse(&mut t, what, 10, 10), []);
        }
        for key in [Key::Tab, Key::Enter, Key::Char(' '), Key::Down] {
            assert_eq!(press(&mut t, key, SHIFT), []);
        }
        assert_eq!(focus::wheel(&mut t, &style, 10, 10, -120), []);
        assert_eq!(focus::leave(&mut t), []);
        focus::cancel(&mut t);
        let mut buf = BackBuffer::new(120, 60).unwrap();
        paint::draw(&t, area, &style, &mut letters, &mut buf);
        assert_eq!((t.focus, t.scroll), (None, 0));
    }
}

// ------------------------------------------------------------------ anything at all

struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() >> 20) as usize % n
    }
    fn one(&mut self, of: usize) -> bool {
        self.below(of) == 0
    }
    fn of<T: Clone>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())].clone()
    }
}

/// The text of the node with the keyboard, which `Tree::caret` is in.
fn text(t: &Tree) -> &str {
    match t.focus.and_then(|id| t.node(id)).map(|n| &n.control) {
        Some(Control::Number { text, .. } | Control::Combo { text, .. }) => text,
        _ => "",
    }
}

fn random_control(d: &mut Dice) -> Control {
    let on = d.one(2);
    match d.below(11) {
        0 => Control::Group { on: d.of(&[None, Some(true), Some(false)]) },
        1 | 2 => Control::Label,
        3 | 4 => Control::Button,
        5 => Control::Tick { on },
        6 | 7 => Control::Radio { on },
        8 => {
            let n = d.below(4);
            combo(&["", "PNG", "a long item with \u{1f30c}", "x"][..n], d.below(5))
        }
        9 => d.of(&[number(1.0, 0.0, 10.0, 2, " %"), number(f64::NAN, f64::MIN, f64::MAX, 9, ""), number(0.0, f64::NEG_INFINITY, -1.0, 255, "\u{b0}")]),
        _ => d.of(&[Control::Slider { value: 9, min: 5, max: -5 }, Control::Progress { percent: Some(255) }, Control::Progress { percent: None }]),
    }
}

fn random_tree(d: &mut Dice) -> Tree {
    let n = d.below(40);
    let words = ["", "OK", "a few words here", "one_very_long_name_without_a_space_in_it.tif", "two\nlines ", "  ", "\u{1f30c}\u{e9} \u{d7}", "\n\n"];
    let nodes = (0..n).map(|i| Node {
        // (Names that come twice, groups that aren't one or come later.)
        id: if d.one(20) { 0 } else { i as Id },
        enabled: !d.one(6),
        shown: !d.one(6),
        inside: if d.one(3) { None } else { Some(d.below(n + 2)) },
        beside: d.one(2),
        grow: d.one(3),
        ..Node::new(0, random_control(d), d.of::<&str>(&words))
    });
    Tree { nodes: nodes.collect(), ..Tree::default() }
}

/// Random trees, sizes and events; after each step what must always hold does.
#[test]
fn nothing_stops_it() {
    let mut d = Dice(0x9e37_79b9_7f4a_7c15);
    let mut steps = 0;
    let mut changes = [0; 3];
    let mut buf = BackBuffer::new(300, 200).unwrap();
    for _ in 0..600 {
        let mut t = random_tree(&mut d);
        let mut style = Style::dark(96);
        let mut letters = BoxFont::new(&style);
        let mut area = Rect::default();
        for step in 0..60 {
            steps += 1;
            if step == 0 || d.one(6) {
                style = at(d.of(&[96, 144, 192, 0, 960]), d.of(&[1.0, 1.5, 2.25, 0.0, f64::NAN]));
                letters = BoxFont::new(&style);
                let of = |d: &mut Dice| d.of(&[0, 1, 2, 7, 30, 90, 200, 357, 1500, -40]);
                let (w, h) = if d.one(2) { (357, 500) } else { (of(&mut d), of(&mut d)) };
                area = Rect { x: d.below(200) as i32 - 60, y: d.below(200) as i32 - 60, w, h };
                layout::place(&mut t, area, &style, &letters);
            }
            let any = if t.nodes.is_empty() { 0 } else { t.nodes[d.below(t.nodes.len())].id };
            let (x, y) = if d.one(2) && t.index(any).is_some() {
                middle(&t, any)
            } else if d.one(20) { (d.next() as i32, d.next() as i32) } else { (area.x + d.below(260) as i32, area.y + d.below(260) as i32) };
            // (Somewhere in the text of the node with the keyboard, as V6 sets it.)
            t.caret = d.of(&[(0, 0), (text(&t).len(), 0), (0, text(&t).len())]);
            let out = match d.below(18) {
                0..=4 => focus::pointer(&mut t, &style, &letters, d.of(&[Pointer::Press, Pointer::Release, Pointer::Move, Pointer::DoubleClick]), x, y),
                5..=7 => {
                    let key = d.of(&[Key::Tab, Key::Tab, Key::Char(' '), Key::Enter, Key::Left, Key::Right, Key::Up, Key::Down, Key::Escape, Key::Char('7'), Key::Home]);
                    focus::key(&mut t, key, Mods { shift: d.one(3), ctrl: d.one(9) }, d.one(3), &|| None)
                }
                8 => focus::wheel(&mut t, &style, x, y, d.of(&[120, -120, 7, i32::MIN, i32::MAX])),
                9 => {
                    focus::cancel(&mut t);
                    focus::leave(&mut t)
                }
                10 => {
                    t.scroll_to(d.next() as i32);
                    Vec::new()
                }
                11..=15 => {
                    let mut out = focus::pointer(&mut t, &style, &letters, Pointer::Press, x, y);
                    out.extend(focus::pointer(&mut t, &style, &letters, Pointer::Release, x, y));
                    out
                }
                _ => {
                    // The model changes something.
                    let n = t.nodes.len();
                    if n > 0 {
                        let i = d.below(n);
                        t.nodes[i].enabled ^= d.one(2);
                        t.nodes[i].shown ^= d.one(3);
                        if d.one(4) {
                            t.nodes[i].control = random_control(&mut d);
                        }
                        if d.one(9) {
                            t.nodes.truncate(i);
                        }
                        t.caret = (0, 0);
                    }
                    Vec::new()
                }
            };
            for c in out {
                let (Change::Pressed(id) | Change::Ticked(id, _)) = c else { continue };
                changes[matches!(c, Change::Ticked(..)) as usize] += 1;
                let i = t.index(id).expect("a node that is there");
                assert!(t.nodes[i].acts() && t.usable(i), "{c:?} of {:?}", t.nodes[i]);
                if let Control::Radio { on } = t.nodes[i].control {
                    changes[2] += 1;
                    let all = super::button::radios(&t, i).filter(|&k| t.nodes[k].control == Control::Radio { on: true }).count();
                    assert!(on && all == 1);
                }
            }
            assert!(t.scroll >= 0 && t.scroll <= (t.height - t.view.h).max(0));
            assert!(text(&t).get(..t.caret.0.max(t.caret.1)).is_some(), "the caret at {:?} in {:?}", t.caret, text(&t));
            if d.one(4) {
                paint::draw(&t, area, &style, &mut letters, &mut buf);
            }
        }
    }
    assert!(steps >= 36_000 && changes.iter().all(|&n| n > 100), "{steps} steps, {changes:?}");
}

// ------------------------------------------------------------------ how long, and to look at

/// The panel as V6 will draw it, for the clock: its fields and drop-downs draw
/// nothing yet, so here they are buttons with the words they would show.
fn full_panel() -> Tree {
    let mut t = panel();
    for n in &mut t.nodes {
        let words = match &n.control {
            Control::Combo { items, chosen, .. } => items[chosen.unwrap()].clone(),
            Control::Number { text, suffix, .. } => format!("{text}{suffix}"),
            _ => continue,
        };
        (n.control, n.words) = (Control::Button, words);
    }
    t
}

/// In a fresh process the first draw (the font, the layout, the drawing), then
/// after a change all of it again and only the button that changed:
/// `DFV_DPI=192 (the test program) how_long --ignored --nocapture`.
#[test]
#[ignore = "a measurement: bench it in fresh processes"]
fn how_long() {
    let of = |name: &str, or: f64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
    let style = at(of("DFV_DPI", 96.0) as u32, of("DFV_TEXT", 1.0));
    let mut t = full_panel();
    let area = Rect { x: 0, y: 0, w: style.px(357.0), h: style.px(900.0) };
    let mut buf = BackBuffer::new(area.w, area.h).unwrap();
    let ms = |t0: std::time::Instant| t0.elapsed().as_secs_f64() * 1e3;
    let t0 = std::time::Instant::now();
    let mut letters = SystemFont::new(&style).unwrap();
    let font = ms(t0);
    layout::place(&mut t, area, &style, &letters);
    let layout = ms(t0) - font;
    paint::draw(&t, area, &style, &mut letters, &mut buf);
    let first = ms(t0);
    let mut times = [Vec::new(), Vec::new(), Vec::new()];
    for k in 0..31 {
        t.hot = Some([LARGEST, CENTRE][k % 2]);
        let t0 = std::time::Instant::now();
        layout::place(&mut t, area, &style, &letters);
        times[0].push(ms(t0));
        paint::draw(&t, area, &style, &mut letters, &mut buf);
        times[1].push(ms(t0));
        t.active = t.hot;
        let t0 = std::time::Instant::now();
        paint::draw(&t, t.node(t.hot.unwrap()).unwrap().rect, &style, &mut letters, &mut buf);
        times[2].push(ms(t0));
        t.active = None;
    }
    let [placed, again, one] = times.map(|mut v| {
        v.sort_by(f64::total_cmp);
        v[15]
    });
    println!("PANEL first {first:.3} font {font:.3} layout {layout:.3} again {again:.3} its layout {placed:.3} one button {one:.3}");
}

/// The panel with the system's font as PNG files, to look at: `DFV_LOOK=folder`.
#[test]
#[ignore = "writes pictures to look at"]
fn to_look_at() {
    let Some(dir) = std::env::var_os("DFV_LOOK").map(PathBuf::from) else { return };
    for (dpi, text, name) in [(96, 1.0, "96"), (144, 1.0, "144"), (192, 1.0, "192"), (96, 1.5, "96_big_words")] {
        let style = at(dpi, text);
        let mut letters = SystemFont::new(&style).unwrap();
        let mut t = panel();
        layout::place(&mut t, column(&style, 1), &style, &letters);
        let area = column(&style, t.height);
        layout::place(&mut t, area, &style, &letters);
        (t.focus, t.hot) = (Some(THIRDS), Some(LEVEL));
        let save = |buf: &BackBuffer, r: Rect, name: String| {
            let rgb: Vec<u8> = buf.copy_rect(r).chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
            write_png(&dir.join(name), (r.w as usize, r.h as usize), &rgb);
        };
        save(&drawn(&t, area, &style, &mut letters), area, format!("panel_{name}.png"));
        let (buf, r) = states(&style, &mut letters);
        save(&buf, r, format!("states_{name}.png"));
    }
}
