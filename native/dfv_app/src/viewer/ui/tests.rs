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
use std::time::{Duration, Instant};

use super::boxfont::BoxFont;
use super::paint::SystemFont;
use super::style::{Role, Style};
use super::{combo, edit, focus, layout, paint, style, tip, Change, Control, Id, Letters, List, Node, Part, Tree};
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
const PPI: Id = 40;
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
    Control::Number { value, text, min, max, step: 1.0, decimals, suffix, wraps: false, live: false }
}

fn combo(items: &[&str], chosen: usize) -> Control {
    Control::Combo { items: items.iter().map(|s| s.to_string()).collect(), chosen: Some(chosen), text: String::new(), typed: false }
}

fn field(text: &str) -> Control {
    Control::Field { text: text.into(), digits: 8 }
}

/// The drop-down of the PPI, in which another number can be typed.
fn ppi(text: &str) -> Control {
    let Control::Combo { items, .. } = combo(&["180", "240", "300", "360", "Native (no resampling)"], 0) else { unreachable!() };
    Control::Combo { chosen: items.iter().position(|i| i == text), items, text: text.into(), typed: true }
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
    line(&mut t, g, vec![words("Width"), is(WIDTH, field("3840")), words("Height"), is(HEIGHT, field("2160")), words("px"), None]);
    let page = t.nodes.len();
    line(&mut t, g, vec![Some((30, Control::Label, "Size")), is(31, combo(&["8 x 10", "24 x 36", "Custom"], 1)), Some((32, Control::Label, "")), button(33, "Swap W/H")]);
    line(&mut t, g, vec![Some((34, Control::Label, "Width")), is(35, field("36")), Some((36, Control::Label, "Height")), is(37, field("24")), Some((38, Control::Label, "in"))]);
    line(&mut t, g, vec![Some((39, Control::Label, "PPI")), is(PPI, ppi("300"))]);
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
    for id in [LARGEST, CENTRE, PPI, FORMAT, COLOUR, PREVIEW, EXPORT, PROGRESS, OPEN, FOLDER] {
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

/// The box font and the system's (macOS has none until L3).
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
    let s = Style::dark(96);
    focus::key(t, &s, &BoxFont::new(&s), key, mods, false, &|| None)
}

/// The key is still down, and the system sends it again.
fn held(t: &mut Tree, key: Key, mods: Mods) -> Vec<Change> {
    let s = Style::dark(96);
    focus::key(t, &s, &BoxFont::new(&s), key, mods, true, &|| None)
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

pub fn read_png(file: &Path, (w, h): (usize, usize)) -> Option<Vec<u8>> {
    let data = std::fs::read(file).ok()?;
    let head = dfv_core::api::png_probe(&data).ok()?;
    if (head.width as usize, head.height as usize) != (w, h) {
        return None;
    }
    let mut rgb = vec![0; w * h * 3];
    let got = dfv_core::api::png_decode(&data, &mut rgb, w * 3, w as u32, h as u32, [0; 3], 1, 0, &AtomicI32::new(0), &mut |_, _| false);
    got.is_ok().then_some(rgb)
}

pub fn write_png(file: &Path, (w, h): (usize, usize), rgb: &[u8]) {
    let mut out = Vec::new();
    // (Filter 0, zlib at its hardest: the smallest for so few colours.)
    dfv_core::api::png_write(&mut out, rgb, w * 3, w as u32, h as u32, None, 0.0, 0, 2, 9, h as u32, 1, &AtomicI32::new(0)).unwrap();
    std::fs::write(file, out).unwrap();
}

/// The column's pixels of `buf`, against the picture kept as `name`.
fn compare(buf: &BackBuffer, area: Rect, name: &str) {
    compare_in("ui/tests", buf, area, name);
}

/// The same with one kept in another folder of the viewer's.
pub fn compare_in(dir: &str, buf: &BackBuffer, area: Rect, name: &str) {
    let rgb: Vec<u8> = buf.copy_rect(area).chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
    let size = (area.w as usize, area.h as usize);
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("src/viewer/{dir}/{name}.png"));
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
    let kinds: [(Control, &str); 13] = [
        (Control::Button, "Center"),
        (Control::Tick { on: false }, "Thirds"),
        (Control::Tick { on: true }, "Thirds"),
        (Control::Radio { on: false }, "Print"),
        (Control::Radio { on: true }, "Print"),
        (Control::Label, "Words"),
        (Control::Progress { percent: Some(70) }, ""),
        (Control::Progress { percent: None }, ""),
        (number(50.0, 1.0, 400.0, 0, " %"), ""),
        (field("3840"), ""),
        (combo(&["PNG", "JPEG 2000"], 0), ""),
        (ppi("300"), ""),
        (Control::Slider { value: 70, min: 1, max: 100 }, ""),
    ];
    let last = kinds.len() as Id;
    let mut area = Rect { x: 0, y: 0, w: style.px(110.0), h: 0 };
    let mut all = BackBuffer::new(1, 1).unwrap();
    for state in 0..5 {
        let mut t = Tree::default();
        for (k, (control, words)) in kinds.iter().enumerate() {
            t.nodes.push(Node { enabled: state != 4, ..Node::new(k as Id, control.clone(), words) });
        }
        t.nodes.push(Node { enabled: state != 4, ..Node::new(last, Control::Group { on: Some(true) }, "Crop") });
        t.nodes.push(Node { inside: Some(last as usize), ..Node::new(last + 1, Control::Label, "Inside") });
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
            // (Fields as the Tab key comes to them, all selected; of a number its
            // upper arrow is held.)
            focus::give(&mut t, id.filter(|_| state > 2), true);
            (t.hot, t.active) = match state {
                1 => (id, None),
                2 | 4 => (id, id),
                _ => (None, None),
            };
            t.part = matches!(t.nodes[i].control, Control::Number { .. }).then_some(Part::Arrow { up: true });
            let one = drawn(&t, area, style, letters);
            let r = t.nodes[i].hit;
            let around = style.px(3.0);
            take(&one, Rect { x: r.x - around, y: r.y, w: r.w + 2 * around, h: r.h });
        }
    }
    (all, Rect { x: 0, y: 0, w: 5 * area.w, h: area.h })
}

/// What is not in `states`, side by side, each in a column of its own: a list
/// open below and one above, a long one with its bar held, carets and
/// selections, the panel scrolled, tips.
fn sheet(style: &Style, letters: &mut dyn Letters) -> (BackBuffer, Rect) {
    let (w, h) = (style.px(150.0), letters.height() * 20);
    let all = Rect { x: 0, y: 0, w: 6 * w, h };
    let mut buf = BackBuffer::new(all.w, h).unwrap();
    let column = |k: i32| Rect { x: k * w, w, ..all };
    let formats = ["JPEG", "PNG", "TIFF", "JPEG 2000 (lossless)", "WebP"];
    let sizes: Vec<String> = (1..=40).map(|k| format!("{k} x {}", k + 2)).collect();
    // The list goes over the button below it, or the ticks above.
    let mut lists = Tree { nodes: vec![Node { grow: true, ..Node::new(1, combo(&formats, 1), "") }, Node::new(2, Control::Button, "Center")], ..Tree::default() };
    lists.list = Some(List { pick: Some(3), ..List::default() });
    let mut above = lists.clone();
    let ticks = (3..20).map(|id| Node::new(id, Control::Tick { on: true }, "Thirds grid"));
    above.nodes.splice(0..0, ticks);
    let mut long = lists.clone();
    long.nodes[0].control = Control::Combo { items: sizes, chosen: Some(23), text: String::new(), typed: false };
    (long.list, long.part) = (Some(List { pick: Some(22), first: 17, from: None }), Some(Part::Handle(0)));
    for (k, t) in [lists, above, long].iter_mut().enumerate() {
        (t.focus, t.active) = (Some(1), Some(1));
        layout::place(t, column(k as i32), style, letters);
        t.scroll_to(i32::MAX);
        paint::draw(t, column(k as i32), style, letters, &mut buf);
    }
    // Each field by itself has the keyboard: the caret at the end, in the middle,
    // at the start; something selected; at the upper limit; a long text, whose
    // caret is at its end, then in its middle.
    let long = "Native (no resampling)";
    let fields = [
        (number(13.0, -180.0, 180.0, 2, "\u{b0}"), (5, 5)),
        (number(13.0, -180.0, 180.0, 2, "\u{b0}"), (2, 2)),
        (field("3840"), (0, 0)),
        (field("3840"), (3, 1)),
        (number(100.0, 1.0, 100.0, 0, " %"), (0, 3)),
        (field(long), (22, 22)),
        (field(long), (15, 7)),
        (ppi(long), (0, 22)),
        (field("caf\u{e9} \u{1f30c}"), (3, 10)),
    ];
    let mut t = Tree { nodes: fields.iter().enumerate().map(|(k, f)| Node { grow: true, ..Node::new(k as Id, f.0.clone(), "") }).collect(), ..Tree::default() };
    layout::place(&mut t, column(3), style, letters);
    paint::draw(&t, column(3), style, letters, &mut buf);
    for (k, (_, caret)) in fields.iter().enumerate() {
        (t.focus, t.caret, t.slid) = (Some(k as Id), *caret, if caret.0 == 15 { style.px(60.0) } else { 0 });
        paint::draw(&t, paint::area_of(&t, k, style), style, letters, &mut buf);
    }
    let mut t = panel();
    layout::place(&mut t, column(4), style, letters);
    // (Its bar held; the one of the second column isn't.)
    (t.focus, t.part) = (Some(THIRDS), Some(Part::Handle(0)));
    t.scroll_to(t.node(THIRDS).unwrap().hit.y - h / 2);
    paint::draw(&t, column(4), style, letters, &mut buf);
    // One tip below its button, one above.
    let tips = ["A print of so many inches at a chosen PPI", "Two words\n\nand more under them"];
    let mut t = Tree { nodes: tips.iter().enumerate().map(|(k, words)| Node { tip: words.to_string(), ..Node::new(k as Id, Control::Button, "Print") }).collect(), ..Tree::default() };
    layout::place(&mut t, column(5), style, letters);
    t.nodes[1].hit.y = h - t.nodes[1].hit.h - style.px(20.0);
    t.nodes[1].rect = t.nodes[1].hit;
    paint::draw(&t, column(5), style, letters, &mut buf);
    for id in [0, 1] {
        tip::draw(&t, id, column(5), style, letters, &mut buf);
    }
    (buf, all)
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
        let (buf, area) = sheet(&style, &mut BoxFont::new(&style));
        compare(&buf, area, &name.replace("states", "open"));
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
                // (Without the bar's margin: it is there only when scrolled.)
                let low = Rect { w: low.w - style.px(layout::MARGIN), ..low };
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

/// An open list drawn strip by strip, through the middle of its rows, is the same
/// as drawn at once, and no strip draws below itself.
#[test]
fn a_cut_row_of_a_list_is_drawn() {
    for dpi in [96, 192] {
        let style = Style::dark(dpi);
        for (name, mut letters) in fonts(&style) {
            let mut t = formats();
            let area = Rect { x: 0, y: 0, w: style.px(140.0), h: style.px(170.0) };
            layout::place(&mut t, area, &style, &*letters);
            (t.active, t.list) = (Some(1), Some(List { pick: Some(2), ..List::default() }));
            let mut buf = BackBuffer::new(area.w, area.h).unwrap();
            buf.fill(area, EDGE);
            for y in (0..area.h).step_by(7) {
                let strip = Rect { y, h: 7.min(area.h - y), ..area };
                paint::draw(&t, strip, &style, &mut *letters, &mut buf);
                let below = Rect { y: y + strip.h, h: area.h - y - strip.h, ..area };
                assert!(buf.copy_rect(below).chunks_exact(4).all(|p| p[..3] == EDGE), "{name} at {dpi}, {y}");
            }
            assert!(buf.copy_rect(area) == drawn(&t, area, &style, &mut *letters).copy_rect(area), "{name} at {dpi}");
        }
    }
}

/// When only the look of nodes changes, drawing `area_of` them, and the place of
/// an open list, gives the same as drawing all: nothing of the keyboard's frame stays behind, and a node that is
/// smaller than its frame draws nothing beside itself.
#[test]
fn a_new_look_needs_only_its_own_area() {
    let mut d = Dice(77);
    let mut rows = 0;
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
            let lists = combo::place(&t, None, &style, &letters);
            focus::give(&mut t, new.0, d.one(2));
            (t.hot, t.active) = (new.1, new.2);
            t.list = d.one(2).then(|| List { pick: Some(d.below(9)), first: d.below(9), from: None });
            t.part = d.of(&[None, Some(Part::Arrow { up: true }), Some(Part::Beside)]).filter(|_| t.active.is_some());
            // (By their names, which can come twice.)
            let nodes = (0..t.nodes.len()).filter(|&i| changed.contains(&Some(t.nodes[i].id))).map(|i| paint::area_of(&t, i, &style));
            for area in nodes.chain(lists).chain(combo::place(&t, None, &style, &letters)) {
                paint::draw(&t, area, &style, &mut letters, &mut buf);
            }
            // Another row of an open list: the two of them.
            if t.open().is_some() {
                let list = t.list.as_mut().unwrap();
                let before = std::mem::replace(&mut list.pick, Some(d.below(9)));
                for k in [before, t.list.unwrap().pick] {
                    if let Some(row) = combo::place(&t, k, &style, &letters) {
                        paint::draw(&t, row, &style, &mut letters, &mut buf);
                    }
                }
                rows += 1;
            }
            let after = buf.copy_rect(area);
            paint::draw(&t, area, &style, &mut letters, &mut buf);
            assert!(after == buf.copy_rect(area), "round {round}: {changed:?} in {t:?}");
        }
    }
    assert!(rows > 20, "{rows}");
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
    sheet(&style, &mut reader);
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
pub fn check_places(t: &Tree, area: Rect, style: &Style, letters: &dyn Letters, what: &str) {
    let within = |a: Rect, b: Rect| a.x >= b.x && a.y >= b.y && a.x + a.w <= b.x + b.w && a.y + a.h <= b.y + b.h;
    let shown: Vec<usize> = (0..t.nodes.len()).filter(|&i| t.seen(i)).collect();
    let all = Rect { h: t.height, ..area };
    for &i in &shown {
        let n = &t.nodes[i];
        // (What only pushes others away can end up behind the edge, unseen.)
        assert!(n.rect.w == 0 || within(n.rect, t.group_of(i).map_or(all, |g| t.nodes[g].rect)), "{what}: {n:?}");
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
pub fn everything_has_its_place() {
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
    // Words that go below stay at the right as a control does, and what is left above
    // has all of its line, to the edge.
    let grows = |t: &[(Control, &'static str)], w: i32| {
        let nodes = t.iter().enumerate().map(|(k, (c, words))| Node { beside: k > 0, grow: k < 2, ..Node::new(k as Id, c.clone(), words) });
        let mut t = Tree { nodes: nodes.collect(), ..Tree::default() };
        layout::place(&mut t, Rect { x: 0, y: 0, w: w + 20, h: 100 }, &style, &letters);
        t.nodes.iter().map(|n| (n.rect.x - 10, n.rect.y - 10, n.rect.w)).collect::<Vec<_>>()
    };
    let list = combo(&["A drop-down's long words"], 0);
    assert_eq!(grows(&[(list.clone(), ""), push.clone(), (Control::Label, "Inches")], 100), [(0, 0, 100), (0, 29, 64), (64, 29, 36)]);
    assert_eq!(at(&[button("Swap W/H"), push.clone(), push.clone(), button("Level")], 100).0, [(0, 0, 68), (0, 33, 25), (25, 33, 25), (50, 29, 50)]);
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

// ------------------------------------------------------------------ what is typed

const CTRL: Mods = Mods { shift: false, ctrl: true };
const BOTH: Mods = Mods { shift: true, ctrl: true };

/// One control in a column of its own at 96 dpi, and a button below it; the
/// keyboard comes to it by the Tab key.
fn alone(control: Control) -> Tree {
    let mut t = Tree { nodes: vec![Node { grow: true, ..Node::new(1, control, "") }, Node::new(2, Control::Button, "OK")], ..Tree::default() };
    let s = Style::dark(96);
    layout::place(&mut t, Rect { x: 0, y: 0, w: 140, h: 400 }, &s, &BoxFont::new(&s));
    assert_eq!(press(&mut t, Key::Tab, NONE), [Change::Look]);
    t
}

fn types(t: &mut Tree, s: &str) {
    for c in s.chars() {
        assert_eq!(press(t, Key::Char(c), NONE).len(), 1, "{c:?}: a field takes every letter");
    }
}

/// Ctrl+V with `s` in the clipboard.
fn paste(t: &mut Tree, s: &str) -> Vec<Change> {
    let style = Style::dark(96);
    focus::key(t, &style, &BoxFont::new(&style), Key::Char('v'), CTRL, false, &|| Some(s.into()))
}

/// A number as in 1.1.0's panel: quality, scale, angle.
fn quality(v: f64) -> Tree {
    alone(number(v, 1.0, 100.0, 0, ""))
}
fn scale(v: f64) -> Tree {
    alone(number(v, 1.0, 400.0, 0, " %"))
}
fn angle(v: f64) -> Tree {
    let Control::Number { value, text, min, max, decimals, suffix, .. } = number(v, -180.0, 180.0, 2, "\u{b0}") else { unreachable!() };
    alone(Control::Number { value, text, min, max, step: 0.5, decimals, suffix, wraps: true, live: false })
}

/// The number's value.
fn value(t: &Tree) -> f64 {
    let Control::Number { value, .. } = t.nodes[0].control else { panic!() };
    value
}

/// The letters a number takes, and what it is after Enter: as Qt's QSpinBox and
/// QDoubleSpinBox with 1.1.0's limits (tried offscreen), but for the last lines.
#[test]
fn numbers_are_typed() {
    let all: [(fn(f64) -> Tree, f64, &str, &str, f64); 18] = [
        (quality, 90.0, "5", "5", 5.0),
        // The third 5 would be more than 100.
        (quality, 90.0, "555", "55", 55.0),
        (quality, 90.0, "a-.", "90", 90.0),
        (quality, 90.0, "7.5", "75", 75.0),
        (quality, 90.0, "007", "007", 7.0),
        // Too little, which it had to be on the way to "05": the one before comes back.
        (quality, 90.0, "0", "0", 90.0),
        (scale, 100.0, "2505", "250", 250.0),
        (scale, 100.0, "401", "40", 40.0),
        (angle, 13.0, "-", "-", 13.0),
        (angle, 13.0, "-18", "-18", -18.0),
        (angle, 13.0, "-180.5", "-180.", -180.0),
        (angle, 13.0, ".5", ".5", 0.5),
        (angle, 13.0, "1.234", "1.23", 1.23),
        (angle, 13.0, "1e1", "11", 11.0),
        (angle, 13.0, "13", "13", 13.0),
        // Not Qt's, which makes 125 of it.
        (angle, 13.0, "12,5", "12.5", 12.5),
        (angle, 13.0, "-0", "-0", 0.0),
        (quality, 90.0, "1,5", "15", 15.0),
    ];
    for (new, was, keys, typed, after) in all {
        for how in 0..4 {
            let mut t = new(was);
            let suffix = matches!(&t.nodes[0].control, Control::Number { suffix, .. } if *suffix == "\u{b0}");
            assert_eq!((t.caret, edit::selected(&t).len()), ((0, text(&t).len()), text(&t).len()), "all is selected");
            types(&mut t, keys);
            let caret = if keys == "a-." { (0, 2) } else { (typed.len(), typed.len()) };
            assert_eq!((text(&t), t.caret), (typed, caret), "{keys}");
            assert_eq!(value(&t), was, "nothing counts yet");
            let out = match how {
                0 => press(&mut t, Key::Enter, NONE),
                1 => press(&mut t, Key::Tab, NONE),
                2 => focus::leave(&mut t),
                _ => mouse(&mut t, Pointer::Press, 130, 390),
            };
            assert_eq!(value(&t), after, "{keys}");
            assert_eq!(out, if after == was { [Change::Look] } else { [Change::Number(1, after)] }, "{keys}");
            let Control::Number { text, .. } = &t.nodes[0].control else { panic!() };
            assert_eq!(*text, format!("{:.*}", if suffix { 2 } else { 0 }, after + 0.0), "{keys}");
            // Enter: all is selected again, and once more it is nothing new.
            if how == 0 {
                assert_eq!((t.focus, t.caret), (Some(1), (0, text.len())));
                assert_eq!(press(&mut t, Key::Enter, NONE), [Change::Look]);
            }
        }
    }
}

/// One that is `live`, as 1.1.0's qualities: told with every letter, as Qt does.
#[test]
fn a_live_number_counts_while_it_is_typed() {
    let new = |v: f64| {
        let Control::Number { value, text, min, max, step, decimals, suffix, wraps, .. } = number(v, 1.0, 100.0, 0, "") else { unreachable!() };
        alone(Control::Number { value, text, min, max, step, decimals, suffix, wraps, live: true })
    };
    let told = |v: f64| Change::Number(1, v);
    let look = Change::Look;
    let all: [(&str, &[Change], &str, f64); 8] = [
        ("75", &[told(7.0), told(75.0)], "75", 75.0),
        ("555", &[told(5.0), told(55.0), look], "55", 55.0),
        ("007", &[look, look, told(7.0)], "007", 7.0),
        ("90", &[told(9.0), told(90.0)], "90", 90.0),
        // Not a number of its own yet: the one before stays.
        ("0", &[look], "0", 90.0),
        ("x", &[look], "90", 90.0),
        ("100", &[told(1.0), told(10.0), told(100.0)], "100", 100.0),
        ("12\u{8}\u{8}", &[told(1.0), told(12.0), told(1.0), look], "", 1.0),
    ];
    for (keys, changes, typed, after) in all {
        for how in 0..3 {
            let mut t = new(90.0);
            let out: Vec<Change> = keys.chars().flat_map(|c| press(&mut t, if c == '\u{8}' { Key::Backspace } else { Key::Char(c) }, NONE)).collect();
            assert_eq!((&out[..], text(&t), value(&t)), (changes, typed, after), "{keys:?}");
            // It is told already: what is left is how it is shown.
            let out = match how {
                0 => press(&mut t, Key::Enter, NONE),
                1 => press(&mut t, Key::Tab, NONE),
                _ => focus::leave(&mut t),
            };
            assert_eq!((out, value(&t), t.typed), (vec![look], after, false), "{keys:?}");
            t.focus = Some(1);
            assert_eq!(text(&t), format!("{after}"));
        }
    }
    let mut t = new(7.0);
    press(&mut t, Key::Home, NONE);
    assert_eq!((press(&mut t, Key::Char('0'), NONE), text(&t)), (vec![look], "07"), "no other number");
    let mut t = new(90.0);
    assert_eq!((paste(&mut t, "42"), paste(&mut t, "42"), value(&t)), (vec![told(42.0)], vec![look], 42.0), "4242 is too much");
    types(&mut t, "");
    press(&mut t, Key::Char('a'), CTRL);
    assert_eq!((press(&mut t, Key::Char('2'), NONE), press(&mut t, Key::Up, NONE), text(&t)), (vec![told(2.0)], vec![told(3.0)], "3"));
}

#[test]
fn a_number_is_shown_as_it_counts() {
    let shown = |v, n| edit::shown(v, n);
    assert_eq!((shown(13.0, 2), shown(-0.001, 2), shown(-0.0, 0), shown(-10.0, 0)), ("13.00".into(), "0.00".into(), "0".into(), "-10".into()));
    assert_eq!((shown(-0.006, 2), shown(2.5, 0), shown(f64::NAN, 1)), ("-0.01".into(), "2".into(), "NaN".into()));
}

#[test]
fn a_number_goes_in_steps() {
    // 1.1.0's: a step, ten of them with Ctrl or by a page; at the end it stops.
    let mut t = quality(90.0);
    let go = |t: &mut Tree, key, mods| press(t, key, mods)[0];
    assert_eq!(go(&mut t, Key::Up, NONE), Change::Number(1, 91.0));
    assert_eq!((text(&t), t.caret), ("91", (0, 2)));
    assert_eq!(go(&mut t, Key::PageUp, NONE), Change::Number(1, 100.0));
    assert_eq!(go(&mut t, Key::Up, NONE), Change::Look);
    assert_eq!(go(&mut t, Key::Down, CTRL), Change::Number(1, 90.0));
    assert_eq!(go(&mut t, Key::PageDown, NONE), Change::Number(1, 80.0));
    assert_eq!(go(&mut t, Key::PageDown, CTRL), Change::Number(1, 70.0));
    assert_eq!(go(&mut t, Key::Up, SHIFT), Change::Number(1, 71.0));
    // From what is typed; from what isn't a number back to the one before.
    types(&mut t, "25");
    assert_eq!(go(&mut t, Key::Up, NONE), Change::Number(1, 26.0));
    types(&mut t, "0");
    assert_eq!((go(&mut t, Key::Up, NONE), text(&t)), (Change::Look, "26"));
    // One that wraps stops at its end first and goes on from there.
    let mut t = angle(179.75);
    for (key, to) in [(Key::Up, 180.0), (Key::Up, -180.0), (Key::Down, 180.0), (Key::Down, 179.5), (Key::PageUp, 180.0), (Key::PageUp, -180.0)] {
        assert_eq!(go(&mut t, key, NONE), Change::Number(1, to));
    }
    let mut t = angle(0.25);
    assert_eq!((go(&mut t, Key::Down, NONE), go(&mut t, Key::Up, NONE)), (Change::Number(1, -0.25), Change::Number(1, 0.25)));
    // No digits come up that aren't shown: 0.1 ten times is 1.
    let mut t = angle(0.0);
    let Control::Number { step, .. } = &mut t.nodes[0].control else { panic!() };
    *step = 0.1;
    for _ in 0..10 {
        press(&mut t, Key::Up, NONE);
    }
    assert_eq!((value(&t), text(&t)), (1.0, "1.00"));
}

/// The arrows by the pointer, once and held; the wheel by notches and by less.
#[test]
fn arrows_and_the_wheel() {
    let mut t = quality(50.0);
    t.focus = Some(2);
    let r = t.nodes[0].rect;
    let (up, down) = ((r.x + r.w - 9, r.y + 5), (r.x + r.w - 9, r.y + r.h - 5));
    let again = |t: &mut Tree, at: (i32, i32)| focus::again(t, &Style::dark(96), &BoxFont { dpi: 96 }, at.0, at.1);
    assert_eq!(again(&mut t, up), [], "nothing is held");
    assert_eq!(mouse(&mut t, Pointer::Press, up.0, up.1), [Change::Number(1, 51.0)]);
    assert_eq!((t.focus, t.part, t.caret), (Some(1), Some(Part::Arrow { up: true }), (0, 2)));
    assert_eq!(again(&mut t, up), [Change::Number(1, 52.0)]);
    // Beside the arrow it waits, and doesn't select.
    mouse(&mut t, Pointer::Move, r.x + 3, up.1);
    assert_eq!((again(&mut t, (r.x + 3, up.1)), again(&mut t, down), t.caret), (vec![], vec![], (0, 2)));
    assert_eq!([(r.x + r.w, up.1), (up.0, r.y - 1)].map(|at| again(&mut t, at)), [vec![], vec![]]);
    let mut off = t.clone();
    off.nodes[0].enabled = false;
    assert_eq!(again(&mut off, up), [], "switched off meanwhile");
    off.nodes[0].enabled = true;
    assert_eq!((off.part, again(&mut off, up)), (None, vec![]), "and not held any more when it is back");
    assert_eq!(mouse(&mut t, Pointer::Release, up.0, up.1), [Change::Look]);
    assert_eq!((t.active, t.part, again(&mut t, up)), (None, None, vec![]));
    let what = [Pointer::Press, Pointer::Release, Pointer::DoubleClick, Pointer::Release];
    let all: Vec<Change> = what.iter().flat_map(|&w| mouse(&mut t, w, down.0, down.1)).filter(|c| *c != Change::Look).collect();
    assert_eq!(all, [Change::Number(1, 51.0), Change::Number(1, 50.0)]);
    // To the pixel: where the arrows begin, and the lower one.
    for (x, y, part) in [(18, 11, Some(Part::Arrow { up: false })), (18, 10, Some(Part::Arrow { up: true })), (19, 10, None)] {
        let mut t = quality(50.0);
        mouse(&mut t, Pointer::Press, r.x + r.w - x, r.y + y);
        assert_eq!((t.active, t.part, r.h), (Some(1), part, 23), "{x}, {y}");
    }

    let turn = |t: &mut Tree, delta: i32| focus::wheel(t, &Style::dark(96), r.x + 3, r.y + 3, delta);
    assert_eq!((turn(&mut t, 120), turn(&mut t, -240)), (vec![Change::Number(1, 51.0)], vec![Change::Number(1, 49.0)]));
    assert_eq!([turn(&mut t, 50), turn(&mut t, 50), turn(&mut t, 50)], [[Change::Look], [Change::Look], [Change::Number(1, 50.0)]]);
    assert_eq!((turn(&mut t, i32::MAX), turn(&mut t, 120)), (vec![Change::Number(1, 100.0)], vec![Change::Look]), "at its end it is still its own");
    // It brings the keyboard, and what was typed elsewhere counts.
    let mut t = placed(900);
    assert_eq!(click(&mut t, QUALITY), []);
    press(&mut t, Key::Char('a'), CTRL);
    types(&mut t, "33");
    let (x, y) = middle(&t, ANGLE);
    assert_eq!(focus::wheel(&mut t, &Style::dark(96), x, y, 120), [Change::Number(QUALITY, 33.0), Change::Number(ANGLE, 14.0)]);
    assert_eq!((t.focus, t.scroll), (Some(ANGLE), 0));
    // Two halves of a notch on two of them are none.
    assert_eq!(focus::wheel(&mut t, &Style::dark(96), x, y, 60), [Change::Look]);
    let (x, y) = middle(&t, QUALITY);
    assert_eq!(focus::wheel(&mut t, &Style::dark(96), x, y, 60), [Change::Look]);
    // Off, it is as nothing: the column scrolls.
    let mut t = placed(300);
    t.node_mut(CROP).unwrap().control = Control::Group { on: Some(false) };
    t.scroll_to(200);
    let (x, y) = middle(&t, ANGLE);
    assert_eq!(focus::wheel(&mut t, &Style::dark(96), x, y, -120), [Change::Look]);
    assert_eq!((t.scroll, t.focus), (260, None));
}

/// An arrow that leads nowhere is as one that is off.
#[test]
fn arrows_that_lead_nowhere_are_dim() {
    let style = Style::dark(96);
    let bright = |t: &Tree| {
        let r = t.nodes[0].rect;
        let buf = drawn(t, t.view, &style, &mut BoxFont::new(&style));
        [0, r.h / 2].map(|y| {
            let half = buf.copy_rect(Rect { x: r.x + r.w - 17, y: r.y + y + 2, w: 15, h: r.h / 2 - 3 });
            half.chunks_exact(4).any(|p| p[0] > 180)
        })
    };
    let looks = [quality(1.0), quality(50.0), quality(100.0), angle(180.0), angle(-180.0)].map(|t| bright(&t));
    assert_eq!(looks, [[true, false], [true, true], [false, true], [true, true], [true, true]]);
}

/// Carets and selections, in words as they are typed.
#[test]
fn keys_move_the_caret() {
    // (e with its accent is two bytes, the picture four.)
    let words = "a caf\u{e9} \u{1f30c}, (13.00 in)";
    let mut t = alone(field(words));
    let mut on = |keys: &[(Key, Mods)]| {
        for &(key, mods) in keys {
            assert_eq!(press(&mut t, key, mods), [Change::Look], "{key:?}");
        }
        (t.caret, edit::selected(&t).to_string())
    };
    let n = words.len();
    assert_eq!(on(&[]), ((0, n), words.into()));
    // From a selection to its ends, not a letter further.
    assert_eq!(on(&[(Key::Right, NONE)]).0, (n, n));
    assert_eq!(on(&[(Key::Char('a'), CTRL)]).0, (0, n), "the caret behind it");
    assert_eq!(on(&[(Key::Char('a'), CTRL), (Key::Left, NONE)]).0, (0, 0));
    assert_eq!(on(&[(Key::Left, NONE)]).0, (0, 0));
    assert_eq!(on(&[(Key::End, NONE), (Key::Right, NONE)]).0, (n, n));
    assert_eq!(on(&[(Key::Home, NONE), (Key::Right, SHIFT), (Key::Right, SHIFT), (Key::Right, SHIFT)]).1, "a c");
    assert_eq!(on(&[(Key::Left, SHIFT)]).1, "a ");
    assert_eq!(on(&[(Key::Right, NONE)]).0, (2, 2));
    // Whole letters, however many bytes.
    assert_eq!(on(&[(Key::Right, NONE), (Key::Right, NONE), (Key::Right, NONE), (Key::Right, NONE)]).0, (7, 7));
    assert_eq!(on(&[(Key::Left, NONE)]).0, (5, 5));
    assert_eq!(on(&[(Key::End, SHIFT)]).0, (5, n));
    assert_eq!(on(&[(Key::Home, SHIFT)]).0, (5, 0));
    // By words: over one and the spaces behind it.
    let mut stops = vec![on(&[(Key::Home, NONE)]).0 .1];
    while *stops.last().unwrap() < n {
        stops.push(on(&[(Key::Right, CTRL)]).0 .1);
    }
    assert_eq!(stops, [0, 2, 8, 12, 14, 15, 21, 23, 24]);
    let mut back = vec![n];
    while *back.last().unwrap() > 0 {
        back.push(on(&[(Key::Left, CTRL)]).0 .1);
    }
    back.reverse();
    assert_eq!(back, stops);
    assert_eq!(on(&[(Key::End, NONE), (Key::Left, BOTH), (Key::Left, BOTH), (Key::Left, BOTH)]).1, "13.00 in)");
}

#[test]
fn keys_take_letters_away() {
    let mut t = alone(field("one two \u{1f30c}\u{e9}"));
    let mut on = |key: Key, mods: Mods| {
        assert_eq!(press(&mut t, key, mods), [Change::Look]);
        (text(&t).to_string(), t.caret.1)
    };
    on(Key::End, NONE);
    assert_eq!(on(Key::Backspace, NONE), ("one two \u{1f30c}".into(), 12));
    assert_eq!(on(Key::Backspace, NONE), ("one two ".into(), 8));
    assert_eq!(on(Key::Delete, NONE), ("one two ".into(), 8));
    assert_eq!(on(Key::Backspace, CTRL), ("one ".into(), 4));
    assert_eq!(on(Key::Home, NONE).1, 0);
    assert_eq!(on(Key::Backspace, NONE), ("one ".into(), 0));
    assert_eq!(on(Key::Delete, NONE), ("ne ".into(), 0));
    on(Key::Right, SHIFT);
    assert_eq!(on(Key::Delete, NONE), ("e ".into(), 0));
    on(Key::Right, SHIFT);
    assert_eq!(on(Key::Backspace, NONE), (" ".into(), 0));
    assert_eq!(on(Key::Delete, CTRL), ("".into(), 0));
    // Kept as it was typed, and told once.
    assert_eq!(press(&mut t, Key::Enter, NONE), [Change::Typed(1)]);
    assert_eq!(press(&mut t, Key::Enter, NONE), [Change::Look]);
    types(&mut t, "12a");
    assert_eq!((press(&mut t, Key::Tab, NONE), &t.nodes[0].control), (vec![Change::Typed(1)], &field("12a")));
    // Nothing typed, nothing told; and what a field doesn't know is the viewer's.
    assert_eq!(press(&mut t, Key::Tab, SHIFT), [Change::Look]);
    for (key, mods) in [(Key::Up, NONE), (Key::PageDown, NONE), (Key::Escape, NONE), (Key::F11, NONE), (Key::Char('c'), CTRL), (Key::Char('x'), CTRL), (Key::Char('o'), CTRL), (Key::Char('\u{8}'), NONE)] {
        assert_eq!(press(&mut t, key, mods), [], "{key:?}");
    }
    assert_eq!((text(&t), edit::selected(&t)), ("12a", "12a"), "copied by whoever can");
    assert_eq!(focus::leave(&mut t), [Change::Look]);
    // A number: what is left has to become one still.
    let mut t = angle(13.5);
    press(&mut t, Key::Home, NONE);
    assert_eq!((press(&mut t, Key::Char('-'), NONE), text(&t), t.caret), (vec![Change::Look], "-13.50", (1, 1)));
    for _ in 0..3 {
        press(&mut t, Key::Right, NONE);
    }
    press(&mut t, Key::Backspace, NONE);
    assert_eq!((text(&t), t.caret), ("-13.50", (4, 4)), "-1350 can't");
    press(&mut t, Key::Escape, NONE);
    assert_eq!(press(&mut t, Key::Tab, NONE), [Change::Number(1, -13.5)]);
}

#[test]
fn the_clipboard() {
    // What Qt takes, and with the suffix or 12,5 more.
    for (s, typed) in [("250", "250"), (" 250\r\n", "250"), ("250 %", "250"), ("25%", "25"), ("500", "100"), ("1,000", "100"), ("abc", "100"), ("2.5", "100"), ("", "100"), ("  ", "100")] {
        let mut t = scale(100.0);
        assert_eq!((paste(&mut t, s), text(&t)), (vec![Change::Look], typed), "{s:?}");
    }
    let mut t = angle(13.0);
    assert_eq!((paste(&mut t, "12,5\u{b0}"), text(&t)), (vec![Change::Look], "12.5"));
    assert_eq!(press(&mut t, Key::Enter, NONE), [Change::Number(1, 12.5)]);
    paste(&mut t, "1,000");
    assert_eq!(text(&t), "12.50", "a thousand isn't one");
    let mut t = alone(number(12.0, 0.0, 5000.0, 3, ""));
    paste(&mut t, "1,000");
    assert_eq!(text(&t), "12.000", "nor with three decimals");
    // In the middle, and in the place of what is selected.
    let mut t = alone(field("3840"));
    t.caret = (1, 3);
    paste(&mut t, "\u{e9}\n\u{1f30c}");
    assert_eq!((text(&t), t.caret), ("3\u{e9} \u{1f30c}0", (8, 8)));
    // Never too long to show, nor too long to ask.
    paste(&mut t, &"\u{1f30c}".repeat(100_000));
    assert_eq!(text(&t).chars().count(), 100);
    types(&mut t, "1");
    press(&mut t, Key::End, NONE);
    types(&mut t, "1");
    assert_eq!(text(&t).chars().count(), 100);
    let mut t = quality(1.0);
    types(&mut t, &"0".repeat(120));
    assert_eq!(text(&t).len(), 100);
    // No clipboard: the key is taken all the same.
    assert_eq!(press(&mut t, Key::Char('v'), CTRL), [Change::Look]);
    // It is asked for a paste only.
    let style = Style::dark(96);
    for key in [Key::Char('v'), Key::Char('1'), Key::Left] {
        focus::key(&mut t, &style, &BoxFont::new(&style), key, NONE, false, &|| panic!("not asked for"));
    }
}

#[test]
fn the_pointer_selects() {
    // "3840" from x = 16 on, 6 a letter.
    let mut t = alone(field("3840"));
    let mut at = |what, x: i32| {
        let out = mouse(&mut t, what, x, 20);
        (out.len(), t.caret, t.active)
    };
    let mut places = Vec::new();
    for x in [-500, 16, 18, 19, 20, 24, 25, 37, 38, 100] {
        places.push(at(Pointer::Press, x).1 .1);
        at(Pointer::Release, x);
    }
    assert_eq!(places, [0, 0, 0, 0, 1, 1, 1, 3, 4, 4], "to the nearer side of the letter");
    // Dragged, also far away, over the other controls.
    assert_eq!(at(Pointer::Press, 22), (1, (1, 1), Some(1)));
    assert_eq!(at(Pointer::Move, 34), (1, (1, 3), Some(1)));
    assert_eq!(at(Pointer::Move, 35), (0, (1, 3), Some(1)));
    assert_eq!(at(Pointer::Move, 5000), (1, (1, 4), Some(1)));
    assert_eq!(at(Pointer::Move, i32::MIN), (1, (1, 0), Some(1)));
    assert_eq!(at(Pointer::Release, 34), (1, (1, 0), None));
    assert_eq!(at(Pointer::Move, 34), (0, (1, 0), None));
    // A word by a double click, also at the right half of its last letter; the
    // next move changes nothing.
    let mut t = alone(field("(13.00 caf\u{e9})"));
    let word = |t: &mut Tree, letter: i32| {
        for what in [Pointer::Press, Pointer::Release, Pointer::DoubleClick, Pointer::Move, Pointer::Release] {
            mouse(t, what, 16 + 6 * letter + 5, 20);
        }
        edit::selected(t).to_string()
    };
    assert_eq!([0, 1, 3, 5, 6, 7, 10, 11].map(|k| word(&mut t, k)), ["(", "13.00", "13.00", "13.00", " ", "caf\u{e9}", "caf\u{e9}", ")"]);
    assert_eq!(word(&mut t, 15), "(13.00 caf\u{e9})", "behind the end: all");
    // Of a number always all: a point and a minus belong to it.
    let mut t = angle(-13.0);
    assert_eq!(word(&mut t, 2), "-13.00");
}

/// A text wider than its field: the caret is always seen, and the text stays
/// where it is as long as it can.
#[test]
fn a_long_text_moves_in_its_field() {
    let long = "abcdefghijklmnopqrstuvwxyz0123456789";
    // 120 wide, 108 of it for letters: 18.
    let mut t = alone(field(long));
    assert_eq!((t.caret.1, t.slid), (36, (36 - 18) * 6));
    for _ in 0..18 {
        press(&mut t, Key::Left, NONE);
    }
    // (The first press only went to the selection's start.)
    assert_eq!((t.caret.1, t.slid), (0, 0));
    press(&mut t, Key::End, NONE);
    for k in 1..=18 {
        press(&mut t, Key::Left, NONE);
        assert_eq!((t.caret.1, t.slid), (36 - k, 108), "the caret goes, the text stays");
    }
    press(&mut t, Key::Left, NONE);
    assert_eq!((t.caret.1, t.slid), (17, 17 * 6));
    // A click, and the hand that shakes: nothing runs away.
    let x = 16 + 5 * 6;
    mouse(&mut t, Pointer::Press, x, 20);
    for _ in 0..20 {
        assert_eq!(mouse(&mut t, Pointer::Move, x + 1, 20), []);
    }
    assert_eq!((t.caret, t.slid), ((22, 22), 17 * 6));
    // Dragged beyond its end, more of the text comes.
    let mut seen = Vec::new();
    for _ in 0..4 {
        mouse(&mut t, Pointer::Move, 16 + 108 + 14, 20);
        seen.push((t.caret.1, t.slid / 6));
    }
    assert_eq!(seen, [(36, 18); 4]);
    mouse(&mut t, Pointer::Move, 16 - 12, 20);
    assert_eq!((t.caret, t.slid), ((22, 16), 16 * 6));
    mouse(&mut t, Pointer::Release, 0, 0);
    // Letters taken from the end: no room stays empty behind it.
    press(&mut t, Key::End, NONE);
    for k in 1..=20 {
        press(&mut t, Key::Backspace, NONE);
        assert_eq!(t.slid, (18 - k).max(0) * 6);
    }
    // Another one begins with its start: the letter that is clicked is the one that is seen.
    let mut t = alone(field(long));
    t.nodes[1] = Node { grow: true, ..Node::new(2, field(long), "") };
    let s = Style::dark(96);
    layout::place(&mut t, Rect { x: 0, y: 0, w: 140, h: 400 }, &s, &BoxFont::new(&s));
    assert_eq!(t.slid, 108);
    let y = t.nodes[1].rect.y + 9;
    mouse(&mut t, Pointer::Press, 16 + 12, y);
    assert_eq!((t.focus, t.caret, t.slid), (Some(2), (2, 2), 0));
    // A number's suffix is a part of it: that comes back into view first.
    let mut t = scale(1.0);
    types(&mut t, &"0".repeat(20));
    let end = (t.slid, 20 * 6 - (120 - 6 - 18));
    press(&mut t, Key::Backspace, NONE);
    press(&mut t, Key::Backspace, NONE);
    assert_eq!((end.0, t.slid), (end.1, end.1));
    press(&mut t, Key::Backspace, NONE);
    assert_eq!(t.slid, end.1 - 6);
    // Another text from the model while the caret is far behind its end.
    let mut t = alone(field(long));
    t.nodes[0].control = field("\u{e9}\u{e9}");
    let style = Style::dark(96);
    let area = Rect { x: 0, y: 0, w: 140, h: 400 };
    drawn(&t, area, &style, &mut BoxFont::new(&style));
    t.caret = (1, 3);
    assert_eq!(edit::selected(&t), "\u{e9}", "never half a letter");
    types(&mut t, "7");
    assert_eq!((text(&t), t.caret), ("7\u{e9}", (1, 1)));
}

// ------------------------------------------------------------------ lists

/// Six formats in a column 400 high, the list closed.
fn formats() -> Tree {
    alone(combo(&["JPEG", "PNG", "TIFF", "JPEG 2000", "WebP", "PDF"], 1))
}

fn picks(t: &Tree) -> Option<(Option<usize>, usize)> {
    t.open().map(|_| t.list.unwrap()).map(|l| (l.pick, l.first))
}

fn is_chosen(t: &Tree) -> Option<usize> {
    let Control::Combo { chosen, .. } = t.nodes[0].control else { panic!() };
    chosen
}

/// Letters one soon after the other (however busy the PC is) after a pause.
fn word(t: &mut Tree, s: &str) -> Vec<Change> {
    t.word.1 = None;
    let mut out = Vec::new();
    for c in s.chars() {
        out.extend(press(t, Key::Char(c), NONE));
        t.word.1 = Instant::now().checked_add(Duration::from_secs(3600));
    }
    out
}

#[test]
fn a_closed_list_is_chosen_from() {
    let mut t = formats();
    let mut on = |key, mods| press(&mut t, key, mods);
    for (key, to) in [(Key::Up, 0), (Key::Down, 1), (Key::PageDown, 2), (Key::PageUp, 1), (Key::End, 5), (Key::Home, 0)] {
        assert_eq!(on(key, NONE), [Change::Chosen(1, to)], "{key:?}");
    }
    assert_eq!((on(Key::Up, NONE), on(Key::Home, NONE)), (vec![Change::Look], vec![Change::Look]), "at its end it is still its own");
    // By the first letter, on from the one that is chosen, round.
    for (c, to) in [('p', 1), ('P', 5), ('p', 1), ('j', 3), ('j', 0), ('w', 4)] {
        assert_eq!(word(&mut t, &c.to_string()), [Change::Chosen(1, to)], "{c}");
    }
    assert_eq!((word(&mut t, "w"), word(&mut t, "z")), (vec![Change::Look], vec![Change::Look]));
    let mut on = |key, mods| press(&mut t, key, mods);
    for (key, mods) in [(Key::Left, NONE), (Key::Right, NONE), (Key::Escape, NONE), (Key::Backspace, NONE), (Key::Char('p'), CTRL), (Key::Down, CTRL), (Key::Up, CTRL)] {
        assert_eq!(on(key, mods), [], "{key:?} is the viewer's");
    }
    let r = t.nodes[0].rect;
    let turn = |t: &mut Tree, delta| focus::wheel(t, &Style::dark(96), r.x + 5, r.y + 5, delta);
    assert_eq!([turn(&mut t, 120), turn(&mut t, -120), turn(&mut t, -60), turn(&mut t, -60), turn(&mut t, -120)], [[Change::Chosen(1, 3)], [Change::Chosen(1, 4)], [Change::Look], [Change::Chosen(1, 5)], [Change::Look]]);
    // None chosen: the first. And with nothing in it nothing happens.
    t.nodes[0].control = Control::Combo { items: vec!["A".into()], chosen: None, text: String::new(), typed: false };
    assert_eq!(press(&mut t, Key::Up, NONE), [Change::Chosen(1, 0)]);
    t.nodes[0].control = combo(&[], 3);
    for key in [Key::Up, Key::Down, Key::End, Key::Enter, Key::Char('a')] {
        assert_eq!((press(&mut t, key, NONE), t.open()), (vec![Change::Look], None));
    }
}

/// 1.1.0's formats.
const FORMATS: [&str; 16] = [
    "JPEG", "PNG (lossless)", "TIFF (lossless, LZW)", "WebP", "JPEG XL", "AVIF", "JPEG 2000", "JPEG XR",
    "GIF (256 colours)", "BMP (uncompressed)", "TGA (uncompressed)", "QOI (lossless, fast)", "PPM (uncompressed)",
    "FITS (astronomy)", "PDF (one page)", "ICO (Windows icon)",
];

/// The name of a format, typed, chooses that format, from wherever the list was.
/// (Qt, tried, does so too, but for "jpeg" on JPEG, which gives JPEG XL.)
#[test]
fn a_name_is_typed_to_find_it() {
    // What is chosen after `s` typed on item `from` of a closed list, or picked in an open one.
    let after = |items: &[&str], from: usize, s: &str, open: bool| {
        let mut t = alone(combo(items, from));
        if open {
            press(&mut t, Key::Enter, NONE);
        }
        let out = word(&mut t, s);
        assert_eq!(out.len(), s.chars().count(), "every letter is its own");
        if open {
            assert!(out.iter().all(|c| *c == Change::Look) && is_chosen(&t) == Some(from));
            picks(&t).unwrap().0.unwrap()
        } else {
            let last = out.iter().rev().find_map(|c| if let Change::Chosen(1, k) = c { Some(*k) } else { None });
            assert_eq!(is_chosen(&t), last.or(Some(from)), "what is told is what is chosen");
            is_chosen(&t).unwrap()
        }
    };
    for open in [false, true] {
        for from in 0..FORMATS.len() {
            for (k, name) in FORMATS.iter().enumerate() {
                let name = name.split(' ').next().unwrap();
                let to = if name == "JPEG" { 0 } else { k };
                for s in [name.to_string(), name.to_lowercase()] {
                    assert_eq!(after(&FORMATS, from, &s, open), to, "{s} on {}, open: {open}", FORMATS[from]);
                }
            }
            // What isn't there chooses nothing, however it goes on or ends.
            for s in ["heic", "exr", "jxl", "z", "zzz"] {
                let to = if s == "jxl" { after(&FORMATS, from, "j", open) } else { from };
                assert_eq!(after(&FORMATS, from, s, open), to, "{s} on {}", FORMATS[from]);
            }
        }
        // It stays while what is typed still fits, also after a letter that came twice.
        assert_eq!(["jp", "jpe", "tt", "tti"].map(|s| after(&FORMATS, 0, s, open)), [4, 4, 10, 2]);
        // The same letter again goes through all that begin with it.
        assert_eq!(["j", "jj", "jjj", "jjjj", "jjjjj"].map(|s| after(&FORMATS, 0, s, open)), [4, 6, 7, 0, 4]);
        // But where a name begins so, it is that one.
        let sizes = ["8 x 10", "11 x 14", "12 x 18", "16 x 20", "\u{c9}cran"];
        assert_eq!([("11", 0), ("11", 1), ("16", 0), ("1", 1), ("\u{e9}C", 0)].map(|(s, from)| after(&sizes, from, s, open)), [1, 1, 3, 2, 4]);
    }
    // After a second it is another word.
    let mut t = alone(combo(&FORMATS, 0));
    let t0 = Instant::now();
    press(&mut t, Key::Char('p'), NONE);
    let until = t.word.1.unwrap();
    assert!(until >= t0 + Duration::from_secs(1) && until <= Instant::now() + Duration::from_secs(1));
    assert_eq!((is_chosen(&t), word(&mut t, "d"), is_chosen(&t)), (Some(1), vec![Change::Look], Some(1)));
    word(&mut t, "p");
    t.word.1 = t0.checked_sub(Duration::from_millis(1));
    press(&mut t, Key::Char('n'), NONE);
    assert_eq!((is_chosen(&t), t.word.0.as_str()), (Some(12), "n"), "PPM stays");
    // And after anything else that is done.
    let r = t.nodes[0].rect;
    let (x, y) = (r.x + 5, r.y + 5);
    let ends: [&dyn Fn(&mut Tree); 6] = [
        &|t| drop(press(t, Key::Left, NONE)),
        &|t| drop(press(t, Key::Up, NONE)),
        &|t| drop(focus::wheel(t, &Style::dark(96), x, y, 120)),
        &|t| drop(mouse(t, Pointer::Press, x, y)),
        &|t| drop(press(t, Key::Tab, SHIFT)),
        &|t| drop(focus::leave(t)),
    ];
    for end in ends {
        let mut t = alone(combo(&FORMATS, 0));
        word(&mut t, "p");
        mouse(&mut t, Pointer::Move, x, y);
        assert_eq!(t.word.0, "p", "a hand on the mouse ends nothing");
        end(&mut t);
        assert_eq!(t.word, Default::default());
    }
}

#[test]
fn an_open_list_by_keys() {
    for open in [Key::Enter, Key::Char(' ')] {
        let mut t = formats();
        assert_eq!((press(&mut t, open, NONE), picks(&t)), (vec![Change::Look], Some((Some(1), 0))));
        assert_eq!((held(&mut t, open, NONE), picks(&t)), (vec![Change::Look], Some((Some(1), 0))), "held it stays open");
        for (key, to) in [(Key::Down, 2), (Key::Up, 1), (Key::Up, 0), (Key::Up, 0), (Key::End, 5), (Key::Down, 5), (Key::Home, 0), (Key::PageDown, 5), (Key::PageUp, 0), (Key::Char('j'), 3), (Key::Char('J'), 0), (Key::Char('J'), 3), (Key::Home, 0), (Key::Char('?'), 0), (Key::Down, 1), (Key::Down, 2)] {
            assert_eq!((press(&mut t, key, NONE), picks(&t).unwrap().0), (vec![Change::Look], Some(to)), "{key:?}");
        }
        assert_eq!(is_chosen(&t), Some(1), "nothing counts yet");
        // All keys are its own.
        for key in [Key::Left, Key::F11, Key::Delete] {
            assert_eq!(press(&mut t, key, NONE), [Change::Look]);
        }
        assert_eq!(press(&mut t, Key::Escape, NONE), [Change::Look]);
        assert_eq!((t.open(), t.active, is_chosen(&t)), (None, None, Some(1)), "Esc chooses nothing");
        assert_eq!(press(&mut t, Key::Escape, NONE), [], "the next is the viewer's");
        press(&mut t, open, NONE);
        press(&mut t, Key::Down, NONE);
        assert_eq!(press(&mut t, open, NONE), [Change::Chosen(1, 2)]);
        assert_eq!((t.open(), is_chosen(&t), t.focus), (None, Some(2), Some(1)));
        // Chosen again, it is told again: "24 x 36" sets the sizes anew.
        press(&mut t, open, NONE);
        assert_eq!(press(&mut t, open, NONE), [Change::Chosen(1, 2)]);
        assert_eq!((held(&mut t, open, NONE), t.open()), (vec![Change::Look], None), "nor does it open again");
        // Tab closes it and goes on.
        press(&mut t, open, NONE);
        press(&mut t, Key::Down, NONE);
        assert_eq!((press(&mut t, Key::Tab, NONE), t.focus, t.open(), is_chosen(&t)), (vec![Change::Look], Some(2), None, Some(2)));
    }
}

#[test]
fn an_open_list_by_the_pointer() {
    let mut t = formats();
    let r = t.nodes[0].rect;
    let row = |k: i32| (r.x + 9, r.y + r.h * (k + 1) + 3);
    let (x, y) = (r.x + 9, r.y + 9);
    let mut at = |what, (x, y): (i32, i32)| {
        let out = mouse(&mut t, what, x, y);
        (out, picks(&t).map(|p| p.0))
    };
    let look = || vec![Change::Look];
    // A click opens it, one on it again closes it.
    assert_eq!(at(Pointer::Press, (x, y)), (look(), Some(Some(1))));
    assert_eq!(at(Pointer::Release, (x, y)), (vec![], Some(Some(1))));
    assert_eq!(at(Pointer::Press, (x, y)), (look(), None));
    assert_eq!(at(Pointer::Release, (x, y)), (vec![], None));
    // The row under the pointer; it counts when the button comes up.
    at(Pointer::Press, (x, y));
    at(Pointer::Release, (x, y));
    assert_eq!(at(Pointer::Move, row(3)), (look(), Some(Some(3))));
    assert_eq!(at(Pointer::Move, (row(3).0 + 1, row(3).1)), (vec![], Some(Some(3))));
    assert_eq!(at(Pointer::Move, (5000, 5000)).1, Some(Some(3)), "outside the last one stays");
    assert_eq!(at(Pointer::Press, row(0)), (look(), Some(Some(0))));
    assert_eq!(at(Pointer::Release, row(0)), (vec![Change::Chosen(1, 0)], None));
    // Down on the closed one, drawn to a row, up.
    at(Pointer::Press, (x, y));
    at(Pointer::Move, row(5));
    assert_eq!(at(Pointer::Release, row(5)), (vec![Change::Chosen(1, 5)], None));
    // Beside it: closed, nothing chosen, and the button there isn't pressed.
    at(Pointer::Press, (x, y));
    at(Pointer::Release, (x, y));
    at(Pointer::Move, row(2));
    assert_eq!(at(Pointer::Press, (r.x + 9, 380)), (look(), None));
    assert_eq!((is_chosen(&t), t.active, t.focus), (Some(5), None, Some(1)));
    // The list stands over the button below it.
    let (bx, by) = middle(&t, 2);
    mouse(&mut t, Pointer::Press, x, y);
    mouse(&mut t, Pointer::Press, bx, by);
    assert_eq!(mouse(&mut t, Pointer::Release, bx, by), [Change::Chosen(1, 0)]);
    // The mouse taken away leaves it open; the node switched off closes it.
    mouse(&mut t, Pointer::Press, x, y);
    assert_eq!((focus::cancel(&mut t), t.open()), (vec![], Some(0)));
    t.nodes[0].enabled = false;
    assert_eq!(t.open(), None);
    mouse(&mut t, Pointer::Move, row(1).0, row(1).1);
    assert_eq!((t.active, t.list), (None, None));
    // Turned into something else while it was open: as if it had never been.
    let mut t = formats();
    mouse(&mut t, Pointer::Press, x, y);
    t.nodes[0].control = ppi("300");
    mouse(&mut t, Pointer::Release, x, y);
    t.nodes[0].control = field("3");
    mouse(&mut t, Pointer::Move, x, y);
    t.nodes[0].control = ppi("300");
    mouse(&mut t, Pointer::Press, x, y);
    assert_eq!((t.open(), t.active, t.list), (None, Some(1), None), "held by its text");
    // Or while its arrow was held, into something that knows nothing of it.
    let mut t = quality(50.0);
    mouse(&mut t, Pointer::Press, r.x + 60, r.y + 3);
    t.nodes[0].control = combo(&[], 0);
    mouse(&mut t, Pointer::Release, x, y);
    assert_eq!((t.active, t.part), (None, None));
}

/// A click on the closed drop-down's edge that slips onto the list leaves it
/// open and chooses nothing; further than 9 px, as Qt's, it is a row that is meant.
#[test]
fn a_click_that_slips_chooses_nothing() {
    for (dpi, above) in [(96, false), (96, true), (192, false)] {
        let style = Style::dark(dpi);
        let letters = BoxFont::new(&style);
        // (The list goes up where the node is at the bottom.)
        let mut new = formats();
        if above {
            new.nodes.splice(0..0, (3..12).map(|id| Node::new(id, Control::Label, "\n")));
        }
        layout::place(&mut new, Rect { x: 0, y: 0, w: 300, h: if above { 1 } else { 900 } }, &style, &letters);
        if above {
            let h = new.height;
            layout::place(&mut new, Rect { x: 0, y: 0, w: 300, h }, &style, &letters);
        }
        let r = new.node(1).unwrap().rect;
        let (x, edge, on) = if above { (r.x + 40, r.y, -1) } else { (r.x + 40, r.y + r.h - 1, 1) };
        let far = 9 * dpi as i32 / 96;
        // All that is done to it, as (what, how far from the press to the right and over the edge).
        let after = |all: &[(Pointer, i32, i32)]| {
            let mut t = new.clone();
            let mut out = Vec::new();
            for &(what, dx, dy) in all {
                out.extend(focus::pointer(&mut t, &style, &letters, what, x + dx, edge + dy * on));
            }
            out.retain(|c| *c != Change::Look);
            (out, t.open().is_some())
        };
        let nothing = (vec![], true);
        // (Above the last row is the nearest.)
        let row = |k: usize| (vec![Change::Chosen(1, if above { 5 - k } else { k })], false);
        use Pointer::{DoubleClick as Double, Move, Press, Release};
        for d in [1, 4, far] {
            assert_eq!(after(&[(Press, 0, 0), (Move, 0, d), (Release, 0, d)]), nothing, "{d} at {dpi}");
            assert_eq!(after(&[(Press, 0, 0), (Release, 0, d)]), nothing, "without a move before");
        }
        assert_eq!(after(&[(Press, 0, 0), (Move, 0, far + 1), (Release, 0, far + 1)]), row(0));
        assert_eq!(after(&[(Press, 0, 0), (Release, 0, far + 1)]), row(0));
        assert_eq!(after(&[(Press, 0, 0), (Move, far, 1), (Release, far, 1)]), row(0), "both ways count");
        assert_eq!(after(&[(Press, 0, 0), (Move, 0, r.h + 5), (Release, 0, r.h + 5)]), row(1));
        // Away and back: it was drawn there.
        assert_eq!(after(&[(Press, 0, 0), (Move, 0, r.h + 5), (Move, 0, 2), (Release, 0, 2)]), row(0));
        // The second click of two is the same hand; a press by itself means the row.
        assert_eq!(after(&[(Press, 0, 0), (Release, 0, 1), (Double, 0, 1), (Release, 0, 2)]), nothing);
        assert_eq!(after(&[(Press, 0, 0), (Release, 0, 1), (Double, 0, far + 1), (Release, 0, far + 1)]), row(0));
        assert_eq!(after(&[(Press, 0, 0), (Release, 0, 1), (Press, 0, 1), (Release, 0, 1)]), row(0));
    }
}

/// A list whose drop-down is switched off or hidden, or loses the keyboard, is
/// closed for good.
#[test]
fn a_list_that_is_lost_stays_closed() {
    let style = Style::dark(96);
    let letters = BoxFont::new(&style);
    let new = || {
        let mut t = alone(combo(&["JPEG", "PNG"], 1));
        t.nodes[1].control = field("36");
        press(&mut t, Key::Enter, NONE);
        assert_eq!(picks(&t), Some((Some(1), 0)));
        t
    };
    // Whatever comes while it is off, by whatever it is switched off.
    let events: [&dyn Fn(&mut Tree); 8] = [
        &|t| {
            press(t, Key::Tab, NONE);
            assert_eq!(press(t, Key::Char('7'), NONE), [Change::Look]);
            assert_eq!((t.focus, text(t)), (Some(2), "7"));
        },
        &|t| drop(press(t, Key::Down, NONE)),
        &|t| drop(focus::wheel(t, &style, 20, 20, -120)),
        &|t| drop(focus::again(t, &style, &letters, 20, 20)),
        &|t| drop(mouse(t, Pointer::Move, 20, 20)),
        &|t| drop(focus::leave(t)),
        &|t| drop(focus::cancel(t)),
        &|t| layout::place(t, t.view, &style, &letters),
    ];
    let offs: [fn(&mut Tree, bool); 2] = [|t, on| t.nodes[0].enabled = on, |t, on| t.nodes[0].shown = on];
    for event in events {
        for off in offs {
            let mut t = new();
            off(&mut t, false);
            event(&mut t);
            assert_eq!((t.active, t.list), (None, None));
            off(&mut t, true);
            assert_eq!((t.open(), is_chosen(&t)), (None, Some(1)));
            if t.focus == Some(2) {
                assert_eq!(press(&mut t, Key::Escape, NONE), [], "the viewer's");
            }
        }
    }
    // The panel itself gives the keyboard to another.
    let mut t = new();
    t.focus = Some(2);
    assert_eq!((press(&mut t, Key::Char('7'), NONE), t.open(), t.active), (vec![Change::Look], None, None));
    let mut t = new();
    focus::give(&mut t, Some(2), true);
    assert_eq!((t.open(), t.active), (None, None));
    // A button that was held is no more held when it is back.
    let mut t = alone(Control::Button);
    let r = t.nodes[0].rect;
    mouse(&mut t, Pointer::Press, r.x + 3, r.y + 3);
    t.nodes[0].enabled = false;
    let view = t.view;
    layout::place(&mut t, view, &style, &letters);
    t.nodes[0].enabled = true;
    assert_eq!((mouse(&mut t, Pointer::Release, r.x + 3, r.y + 3), t.active), (vec![], None));
}

/// Below, above, or where there is more room, and then with a bar.
#[test]
fn where_a_list_is() {
    let style = Style::dark(96);
    let items: Vec<String> = (0..40).map(|k| format!("{k}")).collect();
    // `before` buttons above it in a column 300 high.
    let list = |before: usize, n: usize, high: i32| {
        let mut t = Tree { nodes: (0..before).map(|k| Node::new(10 + k as Id, Control::Button, "OK")).collect(), ..Tree::default() };
        t.nodes.push(Node { grow: true, ..Node::new(1, Control::Combo { items: items[..n].to_vec(), chosen: Some(n / 2), text: String::new(), typed: false }, "") });
        layout::place(&mut t, Rect { x: 0, y: 0, w: 200, h: high }, &style, &BoxFont::new(&style));
        t.focus = Some(1);
        press(&mut t, Key::Enter, NONE);
        t
    };
    // Which rows a pointer finds going down the column.
    let found = |t: &mut Tree| {
        let mut rows = Vec::new();
        for y in 0..t.view.h {
            t.list.as_mut().unwrap().pick = None;
            mouse(t, Pointer::Move, 20, y);
            rows.extend(t.list.unwrap().pick.map(|k| (k, y)));
        }
        rows.dedup_by_key(|r| r.0);
        (rows.first().copied(), rows.last().copied(), rows.len())
    };
    // 10 to 33 the closed one: ten rows of 23 below.
    assert_eq!(found(&mut list(0, 10, 300)), (Some((0, 33)), Some((9, 33 + 9 * 23)), 10));
    // Not enough room below, but above.
    assert_eq!(found(&mut list(8, 10, 300)), (Some((0, 10 + 8 * 29 - 230)), Some((9, 10 + 8 * 29 - 23)), 10));
    // Nowhere enough: where there is more, as many as fit, the chosen one among them.
    let mut t = list(3, 40, 300);
    let (first, last, n) = found(&mut t);
    assert_eq!((n, first, last.unwrap().1), (7, Some((17, 10 + 3 * 29 + 23)), 10 + 3 * 29 + 23 * 7));
    // The wheel: three rows a notch, wherever the pointer is; its ends.
    let turn = |t: &mut Tree, delta: i32| {
        assert_eq!(focus::wheel(t, &style, -50, 9000, delta), [Change::Look]);
        t.list.unwrap().first
    };
    assert_eq!((turn(&mut t, -120), turn(&mut t, 40), turn(&mut t, -12_000), turn(&mut t, -120)), (20, 19, 33, 33));
    assert_eq!((turn(&mut t, 240), turn(&mut t, 12_000), t.scroll), (27, 0, 0));
    // The keys bring their row into view, a page is what is seen less one.
    let mut go = |key| {
        press(&mut t, key, NONE);
        let list = t.list.unwrap();
        (list.pick.unwrap(), list.first)
    };
    assert_eq!([Key::Home, Key::PageDown, Key::Down, Key::PageDown, Key::Up, Key::End, Key::PageUp, Key::Up].map(&mut go), [(0, 0), (6, 0), (7, 1), (13, 7), (12, 7), (39, 33), (33, 33), (32, 32)]);
    // Its bar: held, drawn to the end, and a page beside it; it chooses nothing.
    let r = t.node(1).unwrap().rect;
    let (x, top) = (r.x + r.w - 5, r.y + r.h);
    press(&mut t, Key::Home, NONE);
    assert_eq!(mouse(&mut t, Pointer::Press, x, top + 3), [Change::Look]);
    assert_eq!(t.part, Some(Part::Handle(3)));
    // (133 pixels to go for 33 rows, to the nearest.)
    assert_eq!([18, 20, 22, 23].map(|y| (mouse(&mut t, Pointer::Move, x, top + 3 + y).len(), t.list.unwrap().first)), [(1, 4), (1, 5), (1, 5), (1, 6)]);
    mouse(&mut t, Pointer::Move, x + 70, top + 7 * 23);
    assert_eq!(t.list.unwrap().first, 33);
    assert_eq!(focus::cancel(&mut t), [Change::Look], "let go, and still open");
    assert_eq!((t.part, t.open().is_some()), (None, true));
    mouse(&mut t, Pointer::Press, x, top + 3);
    assert_eq!((t.part, t.list.unwrap().first), (Some(Part::Beside), 26));
    let on = focus::again(&mut t, &style, &BoxFont::new(&style), x, top + 3);
    assert_eq!((on, t.list.unwrap().first), (vec![Change::Look], 19));
    assert_eq!((mouse(&mut t, Pointer::Release, x, top + 3), t.open().is_some()), (vec![Change::Look], true));
    // A column lower than one row: something still answers, and nothing stops.
    for high in [0, 1, 20, 40] {
        let mut t = list(0, 40, high);
        for key in [Key::Down, Key::End, Key::PageUp, Key::Enter] {
            press(&mut t, key, NONE);
        }
        assert_eq!(t.open(), None);
    }
    // As wide as its longest item, and the bar if there is one.
    let mut t = list(0, 9, 300);
    let wide = |t: &Tree| combo::place(t, None, &style, &BoxFont::new(&style)).unwrap().w;
    let Control::Combo { items, .. } = &mut t.nodes[0].control else { panic!() };
    items[3] = "m".repeat(29);
    assert_eq!(wide(&t), 29 * 6 + 12);
    t.view.h = 200;
    assert_eq!(wide(&t), 29 * 6 + 12 + 10);
    // What of a row is outside the column isn't there. (Scrolled by 1, to show
    // the closed one with some room.)
    let mut t = list(0, 40, 40);
    let letters = BoxFont::new(&style);
    let r = t.node(1).unwrap().rect;
    assert_eq!(combo::place(&t, None, &style, &letters), Some(Rect { y: 32, h: 8, ..r }));
    mouse(&mut t, Pointer::Press, 20, 41);
    assert_eq!((mouse(&mut t, Pointer::Release, 20, 41), t.open()), (vec![], None));
    let mut t = list(0, 40, 40);
    mouse(&mut t, Pointer::Press, 20, 39);
    assert_eq!(mouse(&mut t, Pointer::Release, 20, 39), [Change::Chosen(1, 20)]);
    // Below while it fits there, also with more room above.
    let t = list(6, 4, 300);
    assert_eq!(combo::place(&t, Some(0), &style, &letters).unwrap().y, 10 + 6 * 29 + 23);
    // The column grew while the list was at its end: no empty rows.
    let mut t = list(0, 40, 300);
    press(&mut t, Key::End, NONE);
    assert_eq!(combo::place(&t, Some(0), &style, &letters), None);
    layout::place(&mut t, Rect { x: 0, y: 0, w: 200, h: 2000 }, &style, &letters);
    assert_eq!([0, 39, 40].map(|k| combo::place(&t, Some(k), &style, &letters).map(|r| r.y)), [Some(33), Some(33 + 39 * 23), None]);
}

/// The PPI: one of the list, or any number typed.
#[test]
fn a_list_to_type_in() {
    let mut t = alone(ppi("300"));
    assert_eq!((t.caret, is_chosen(&t)), ((0, 3), Some(2)));
    // Told with every letter; nothing is completed (in 1.1.0 "36" and Enter gave 360).
    for (c, s) in [('3', "3"), ('6', "36")] {
        assert_eq!((press(&mut t, Key::Char(c), NONE), text(&t), is_chosen(&t)), (vec![Change::Typed(1)], s, None));
    }
    assert_eq!((press(&mut t, Key::Enter, NONE), text(&t), t.open()), (vec![Change::Look], "36", None));
    // Enter once more, nothing new typed, opens the list: Esc leaves the text.
    assert_eq!((held(&mut t, Key::Enter, NONE), t.open()), (vec![Change::Look], None), "held it doesn't");
    assert_eq!((press(&mut t, Key::Enter, NONE), picks(&t)), (vec![Change::Look], Some((None, 0))));
    press(&mut t, Key::Down, NONE);
    assert_eq!((press(&mut t, Key::Escape, NONE), text(&t), t.caret), (vec![Change::Look], "36", (2, 2)));
    press(&mut t, Key::Enter, NONE);
    word(&mut t, "24");
    assert_eq!((press(&mut t, Key::Enter, NONE), text(&t), t.typed), (vec![Change::Chosen(1, 1)], "240", false));
    press(&mut t, Key::Backspace, NONE);
    press(&mut t, Key::Backspace, NONE);
    press(&mut t, Key::Backspace, NONE);
    types(&mut t, "36");
    assert_eq!((press(&mut t, Key::Char('0'), NONE), is_chosen(&t)), (vec![Change::Typed(1)], Some(3)), "typed what is in the list");
    assert_eq!(press(&mut t, Key::Left, NONE), [Change::Look]);
    assert_eq!(press(&mut t, Key::Backspace, NONE), [Change::Typed(1)]);
    assert_eq!((text(&t), t.caret), ("30", (1, 1)));
    // A space is a letter here, and any text will do: the panel says what it can't read.
    assert_eq!(press(&mut t, Key::Char(' '), NONE), [Change::Typed(1)]);
    assert_eq!((paste(&mut t, "abc\u{1f30c}"), text(&t)), (vec![Change::Typed(1)], "3 abc\u{1f30c}0"));
    assert_eq!((press(&mut t, Key::Escape, NONE), press(&mut t, Key::Tab, NONE)), (vec![], vec![Change::Look]));
    press(&mut t, Key::Tab, SHIFT);
    // What was typed there isn't the next node's.
    let mut two = alone(ppi("300"));
    two.nodes[1].control = field("36");
    types(&mut two, "72");
    assert_eq!([press(&mut two, Key::Tab, NONE), press(&mut two, Key::Tab, NONE)], [[Change::Look], [Change::Look]]);
    // The arrows and the wheel go through the list.
    types(&mut t, "7");
    assert!(t.typed);
    assert_eq!((press(&mut t, Key::Down, NONE), text(&t), t.caret, t.typed), (vec![Change::Chosen(1, 0)], "180", (3, 3), false));
    assert_eq!((press(&mut t, Key::PageDown, NONE), text(&t)), (vec![Change::Chosen(1, 1)], "240"));
    let r = t.nodes[0].rect;
    assert_eq!(focus::wheel(&mut t, &Style::dark(96), r.x + 3, r.y + 3, -120), [Change::Chosen(1, 2)]);
    assert_eq!((press(&mut t, Key::Home, NONE), t.caret), (vec![Change::Look], (0, 0)), "in the text");
    // A click in the text is the caret's, one on the arrow the list's.
    mouse(&mut t, Pointer::Press, r.x + 6 + 6, r.y + 9);
    mouse(&mut t, Pointer::Move, r.x + 6 + 60, r.y + 9);
    assert_eq!((t.caret, t.open(), t.active), ((1, 3), None, Some(1)));
    mouse(&mut t, Pointer::Release, r.x + 6, r.y + 9);
    assert_eq!(t.active, None);
    // (Only the Tab key selects it all.)
    t.focus = Some(2);
    mouse(&mut t, Pointer::Press, r.x + r.w - 9, r.y + 9);
    assert_eq!((picks(&t), t.caret), (Some((Some(2), 0)), (0, 0)));
    mouse(&mut t, Pointer::Release, r.x + r.w - 9, r.y + 9);
    mouse(&mut t, Pointer::Press, r.x + 9, r.y + r.h * 5 + 3);
    assert_eq!(mouse(&mut t, Pointer::Release, r.x + 9, r.y + r.h * 5 + 3), [Change::Chosen(1, 4)]);
    // (22 letters: what has room for 16 shows the end.)
    assert_eq!((text(&t), t.caret, t.slid), ("Native (no resampling)", (22, 22), 22 * 6 - 96));
}

// ------------------------------------------------------------------ sliders and the bar

#[test]
fn sliders_slide() {
    // 120 wide from 10 on, the handle 16: 104 to go for 99 steps.
    let mut t = alone(Control::Slider { value: 50, min: 1, max: 100 });
    let value = |t: &Tree| if let Control::Slider { value, .. } = t.nodes[0].control { value } else { panic!() };
    for (key, to) in [(Key::Left, 49), (Key::Right, 50), (Key::Up, 51), (Key::Down, 50), (Key::PageUp, 60), (Key::PageDown, 50), (Key::End, 100), (Key::Home, 1), (Key::PageUp, 11), (Key::Left, 10)] {
        assert_eq!((press(&mut t, key, NONE), value(&t)), (vec![Change::Slid(1, to)], to), "{key:?}");
    }
    press(&mut t, Key::Home, NONE);
    assert_eq!((press(&mut t, Key::Left, NONE), press(&mut t, Key::Char('5'), NONE), press(&mut t, Key::Right, CTRL)), (vec![Change::Look], vec![], vec![]));
    let turn = |t: &mut Tree, delta| focus::wheel(t, &Style::dark(96), 60, 20, delta);
    assert_eq!([turn(&mut t, 120), turn(&mut t, 30), turn(&mut t, 30), turn(&mut t, i32::MAX), turn(&mut t, 120)], [[Change::Slid(1, 4)], [Change::Look], [Change::Slid(1, 5)], [Change::Slid(1, 100)], [Change::Look]]);
    // Held at its right edge and drawn back; far beyond both ends.
    let mut at = |what, x| (mouse(&mut t, what, x, 20), value(&t));
    assert_eq!(at(Pointer::Press, 129), (vec![Change::Look], 100));
    assert_eq!(at(Pointer::Move, 129 - 52), (vec![Change::Slid(1, 51)], 51));
    assert_eq!(at(Pointer::Move, i32::MIN).1, 1);
    assert_eq!(at(Pointer::Move, i32::MAX).1, 100);
    assert_eq!(at(Pointer::Release, 40), (vec![Change::Look], 100));
    assert_eq!(at(Pointer::Move, 40).1, 100);
    // Beside the handle: ten towards it, and held on until the handle is there.
    assert_eq!(at(Pointer::Press, 90), (vec![Change::Slid(1, 90)], 90));
    let style = Style::dark(96);
    let mut again = || focus::again(&mut t, &style, &BoxFont::new(&style), 90, 20);
    assert_eq!([again(), again(), again()], [vec![Change::Slid(1, 80)], vec![Change::Slid(1, 70)], vec![]]);
    // (And only then its handle looks held.)
    let at_rest = drawn(&t, t.view, &style, &mut BoxFont::new(&style)).copy_rect(t.view);
    t.part = Some(Part::Handle(0));
    assert!(at_rest != drawn(&t, t.view, &style, &mut BoxFont::new(&style)).copy_rect(t.view));
    t.part = Some(Part::Beside);
    mouse(&mut t, Pointer::Move, 20, 20);
    assert_eq!(value(&t), 70, "only its handle is drawn along");
    mouse(&mut t, Pointer::Release, 20, 20);
    assert_eq!((t.active, t.part), (None, None));
    // Every value has its place, and that place gives the value.
    for v in 1..=100 {
        t.nodes[0].control = Control::Slider { value: v, min: 1, max: 100 };
        let x = (0..140).find(|&x| {
            mouse(&mut t, Pointer::Press, x, 20);
            let on = matches!(t.part, Some(Part::Handle(_)));
            mouse(&mut t, Pointer::Release, x, 20);
            t.nodes[0].control = Control::Slider { value: v, min: 1, max: 100 };
            on
        });
        mouse(&mut t, Pointer::Press, x.unwrap() + 3, 20);
        assert_eq!((mouse(&mut t, Pointer::Move, x.unwrap() + 3, 20), value(&t)), (vec![Change::Look], v));
        mouse(&mut t, Pointer::Release, 0, 0);
    }
}

#[test]
fn the_column_scrolls() {
    let mut t = placed(150);
    let (v, most) = (t.view, t.height - 150);
    let x = v.x + v.w - 5;
    let style = Style::dark(96);
    t.focus = Some(LEVEL);
    // The wheel, sixty pixels a notch, over what doesn't turn itself.
    let turn = |t: &mut Tree, delta| (focus::wheel(t, &style, x, 100, delta).len(), t.scroll);
    assert_eq!([turn(&mut t, -120), turn(&mut t, -10), turn(&mut t, 120), turn(&mut t, 120), turn(&mut t, 120)], [(1, 60), (1, 65), (1, 5), (1, 0), (0, 0)]);
    // The handle, a fifth of the column but never less than 24, held by its middle.
    assert_eq!(mouse(&mut t, Pointer::Press, x, v.y + 12), [Change::Look]);
    assert_eq!((t.part, t.active, t.focus), (Some(Part::Handle(12)), None, Some(LEVEL)));
    let half = (150 - 150 * 150 / t.height) / 2;
    mouse(&mut t, Pointer::Move, x, v.y + 12 + half);
    assert!((t.scroll - most / 2).abs() <= t.height / 150, "{} of {most}", t.scroll);
    // Away from the bar it goes on; no node lights meanwhile.
    assert_eq!(focus::again(&mut t, &style, &BoxFont::new(&style), x, v.y + 149), [], "held it waits for the pointer");
    for (y, to) in [(i32::MIN, 0), (i32::MAX, most), (-9000, 0), (9000, most)] {
        mouse(&mut t, Pointer::Move, v.x + 40, y);
        assert_eq!(t.scroll, to, "{y}");
    }
    assert_eq!(mouse(&mut t, Pointer::Release, v.x + 40, v.y + 40), [Change::Look]);
    assert_eq!((t.part, mouse(&mut t, Pointer::Move, x, v.y + 12).len(), t.scroll), (None, 0, most));
    // Its first pixel is still the handle.
    let top = v.y + 150 - 150 * 150 / t.height;
    for (y, part, to) in [(top, Part::Handle(0), most), (top - 1, Part::Beside, most - 150)] {
        mouse(&mut t, Pointer::Press, x, y);
        assert_eq!((t.part, t.scroll), (Some(part), to));
        mouse(&mut t, Pointer::Release, x, y);
    }
    t.scroll_to(most);
    // Beside it a page, and held on until the handle is there.
    mouse(&mut t, Pointer::Press, x, v.y + 40);
    assert_eq!(t.scroll, most - 150);
    let mut pages = 1;
    while focus::again(&mut t, &style, &BoxFont::new(&style), x, v.y + 40) == [Change::Look] {
        pages += 1;
    }
    let on = t.scroll;
    assert!(pages > 1 && on > 0, "{pages} pages to {on}");
    mouse(&mut t, Pointer::Release, x, v.y + 40);
    assert_eq!(mouse(&mut t, Pointer::Press, x, v.y + 40), [Change::Look]);
    assert!(matches!(t.part, Some(Part::Handle(_))) && t.scroll == on);
    let mut low = placed(60);
    for (y, part) in [(0, Part::Handle(0)), (23, Part::Handle(23)), (24, Part::Beside)] {
        mouse(&mut low, Pointer::Press, x, v.y + y);
        assert_eq!(low.part, Some(part), "never less than 24");
        mouse(&mut low, Pointer::Release, x, v.y + y);
    }
    // In a column lower than that it is all of the bar.
    let mut low = placed(10);
    low.scroll_to(i32::MAX);
    for y in [0, 9] {
        mouse(&mut low, Pointer::Press, x, v.y + y);
        assert_eq!(low.part, Some(Part::Handle(y)));
        mouse(&mut low, Pointer::Release, x, v.y + y);
    }
    // The mouse taken away, and the column grown while it was held.
    assert_eq!((focus::cancel(&mut t), t.part), (vec![Change::Look], None));
    mouse(&mut t, Pointer::Press, x, v.y + 40);
    layout::place(&mut t, column(&style, 900), &style, &BoxFont::new(&style));
    assert_eq!((mouse(&mut t, Pointer::Move, x, 300), t.part, t.scroll), (vec![], None, 0));
    // The node with the keyboard was scrolled away: the next key brings it back.
    let mut t = placed(150);
    t.focus = Some(ANGLE);
    t.scroll_to(i32::MAX);
    assert_eq!(press(&mut t, Key::Up, NONE), [Change::Number(ANGLE, 14.0)]);
    let r = t.scrolled(t.node(ANGLE).unwrap().rect);
    assert!(r.y >= v.y && r.y + r.h <= v.y + v.h, "{r:?}");
}

#[test]
fn a_tip_has_its_place() {
    let style = Style::dark(96);
    let letters = BoxFont::new(&style);
    let mut t = placed(300);
    let window = Rect { x: 0, y: 0, w: 900, h: 340 };
    let mut place = |id: Id, words: &str, area: Rect| {
        t.node_mut(id).unwrap().tip = words.into();
        (tip::place(&t, id, area, &style, &letters), t.scrolled(t.node(id).unwrap().hit))
    };
    // Below, with 4 between and 6 around: the words of one line.
    let (r, n) = place(PRINT, "A print", window);
    assert_eq!(r, Some(Rect { x: n.x, y: n.y + n.h + 4, w: 7 * 6 + 12, h: 15 + 12 }));
    // A long one in lines of at most 320; pushed back inside at the right.
    let help = &["Off: as nearly every program does.", "On: light is mixed as light.", "Better for stars, a little slower."].join("\n\n").repeat(3);
    let (r, n) = place(PRINT, help, Rect { h: 900, ..window });
    assert!(r.unwrap().w <= 332 && r.unwrap().h < 300 && r.unwrap().y == n.y + n.h + 4, "{r:?}");
    let (r, _) = place(FREE, "A print of so many inches", Rect { w: 300, ..window });
    assert_eq!((r.unwrap().x + r.unwrap().w, r.unwrap().w), (300, 25 * 6 + 12));
    // No room below: above. Neither: as low as it can be, whole while it fits.
    let (r, n) = place(SWAP, help, Rect { y: -400, h: 640, ..window });
    assert_eq!(r.unwrap().y + r.unwrap().h + 4, n.y);
    let low = Rect { y: 20, h: 230, ..window };
    let (_, n) = place(SWAP, "A", window);
    let near = Rect { y: n.y - 40, h: 40 + n.h + 40, ..window };
    let (r, _) = place(SWAP, "A\n\nB\n\nC", near);
    assert_eq!((r.unwrap().y + r.unwrap().h, r.unwrap().h), (n.y + n.h + 40, 5 * 15 + 12));
    // To the pixel: it just fits below, and doesn't any more.
    let just = Rect { y: 0, h: n.y + n.h + 4 + 27, ..window };
    assert_eq!(place(SWAP, "A", just).0.unwrap().y, n.y + n.h + 4);
    assert_eq!(place(SWAP, "A", Rect { h: just.h - 1, ..just }).0.unwrap().y, n.y - 4 - 27);
    let (r, _) = place(SWAP, help, Rect { h: 30, w: 50, ..low });
    assert_eq!(r, Some(Rect { x: 2, y: 20, w: 48, h: 30 }));
    // None: no words, hidden, scrolled away, or no room at all.
    assert_eq!((place(PIXELS, "", window).0, place(9999.min(33), "A", window).0), (None, None));
    assert_eq!(place(PRINT, "A", Rect::default()).0, None);
    // (Hidden, and not laid out again yet.)
    t.node_mut(PRINT).unwrap().shown = false;
    assert_eq!(tip::place(&t, PRINT, window, &style, &letters), None);
    t.node_mut(PRINT).unwrap().shown = true;
    assert!(tip::place(&t, PRINT, window, &style, &letters).is_some());
    t.scroll_to(i32::MAX);
    assert_eq!(tip::place(&t, PRINT, window, &style, &letters), None);
    // Drawn, it is there and nowhere else.
    let mut t = placed(300);
    t.node_mut(PRINT).unwrap().tip = help.into();
    let mut buf = BackBuffer::new(900, 340).unwrap();
    let whole = Rect { x: 0, y: 0, w: 900, h: 340 };
    buf.fill(whole, EDGE);
    let r = tip::place(&t, PRINT, whole, &style, &letters).unwrap();
    tip::draw(&t, PRINT, whole, &style, &mut BoxFont::new(&style), &mut buf);
    for (i, p) in buf.copy_rect(whole).chunks_exact(4).enumerate() {
        let (x, y) = ((i % 900) as i32, (i / 900) as i32);
        assert_eq!(p[..3] != EDGE, x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h, "({x}, {y})");
    }
}

/// The system's font draws many lines at once as it draws them one by one.
#[test]
fn many_lines_are_as_one_by_one() {
    for dpi in [96, 144] {
        let style = Style::dark(dpi);
        for (name, mut letters) in fonts(&style) {
            let h = letters.height() + 4;
            let lines = ["JPEG 2000 (lossless)", "", "\u{1f30c}\u{e9} \u{d7} and more than there is room for", "PNG"];
            let lines: Vec<_> = lines.iter().enumerate().map(|(k, s)| (Rect { x: 3, y: k as i32 * h, w: 150, h }, s.to_string(), [230, 60 * k as u8, 90], if k == 3 { Align::Centre } else { Align::Left })).collect();
            let new = || {
                let mut buf = BackBuffer::new(170, 4 * h).unwrap();
                buf.fill(Rect { x: 0, y: 0, w: 170, h: 4 * h }, [40, 40, 44]);
                buf
            };
            let (mut all, mut one) = (new(), new());
            letters.draw_all(&mut all, &lines);
            letters.draw_all(&mut all, &[]);
            for (r, s, c, align) in &lines {
                letters.draw(&mut one, *r, s, *c, *align);
            }
            assert!(all.pixels() == one.pixels(), "{name} at {dpi}");
            assert!(all.pixels() != new().pixels(), "{name} at {dpi}");
        }
    }
}

// ------------------------------------------------------------------ anything at all

pub struct Dice(pub u64);

impl Dice {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() >> 20) as usize % n
    }
    pub fn one(&mut self, of: usize) -> bool {
        self.below(of) == 0
    }
    pub fn of<T: Clone>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())].clone()
    }
}

/// The text of the node with the keyboard, which `Tree::caret` is in.
fn text(t: &Tree) -> &str {
    match t.focus.and_then(|id| t.node(id)).map(|n| &n.control) {
        Some(Control::Number { text, .. } | Control::Field { text, .. } | Control::Combo { text, .. }) => text,
        _ => "",
    }
}

fn random_control(d: &mut Dice) -> Control {
    let on = d.one(2);
    match d.below(14) {
        0 => Control::Group { on: d.of(&[None, Some(true), Some(false)]) },
        1 | 2 => Control::Label,
        3 | 4 => Control::Button,
        5 => Control::Tick { on },
        6 | 7 => Control::Radio { on },
        8 => {
            let n = d.below(4);
            combo(&["", "PNG", "a long item with \u{1f30c}", "x"][..n], d.below(5))
        }
        9 => {
            let kinds = [number(1.0, 0.0, 10.0, 2, " %"), number(f64::NAN, f64::MIN, f64::MAX, 9, ""), number(0.0, f64::NEG_INFINITY, -1.0, 255, "\u{b0}"), number(5.0, 9.0, -9.0, 1, ""), number(1.0, 0.0, f64::NAN, 1, "\u{1f30c}")];
            let mut c = d.of(&kinds);
            if let Control::Number { wraps, step, text, live, .. } = &mut c {
                (*wraps, *step, *live) = (on, d.of(&[1.0, 0.5, 0.0, -2.0, 1e300, f64::NAN]), d.one(2));
                if d.one(4) {
                    *text = random_text(d);
                }
            }
            c
        }
        10 => d.of(&[Control::Slider { value: 9, min: 5, max: -5 }, Control::Slider { value: 0, min: i32::MIN, max: i32::MAX }, Control::Progress { percent: Some(255) }, Control::Progress { percent: None }]),
        11 => Control::Field { text: random_text(d), digits: d.of(&[0, 1, 8, 255]) },
        12 => Control::Combo { items: (0..d.below(60)).map(|_| random_text(d)).collect(), chosen: on.then(|| d.below(60)), text: random_text(d), typed: d.one(2) },
        _ => {
            let min = d.of(&[1, 1, -20]);
            let mut all = [Control::Slider { value: 7, min, max: 100 }, number(7.0, min as f64, 100.0, 0, " %"), number(13.0, -180.0, 180.0, 2, "\u{b0}")];
            if let Control::Number { live, .. } = &mut all[1] {
                *live = on;
            }
            d.of(&all)
        }
    }
}

/// A few letters from anywhere in Unicode, or many.
pub fn random_text(d: &mut Dice) -> String {
    let n = if d.one(9) { d.below(130) } else { d.below(6) };
    (0..n).map(|_| random_letter(d)).collect()
}

pub fn random_letter(d: &mut Dice) -> char {
    // Digits and signs; what is put onto the letter before, written to the left,
    // of two units in UTF-16; and all there is.
    let from: (u32, u32) = d.of(&[(0x20, 0x5f), (0x2c, 0x0e), (0x2c, 0x0e), (0x300, 0x70), (0x5d0, 0x90), (0x1f300, 0x400), (0, 0x110000)]);
    char::from_u32(from.0 + d.below(from.1 as usize) as u32).unwrap_or('\u{fffd}')
}

pub fn random_tree(d: &mut Dice) -> Tree {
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
        tip: if d.one(3) { random_text(d) } else { String::new() },
        ..Node::new(0, random_control(d), d.of::<&str>(&words))
    });
    Tree { nodes: nodes.collect(), ..Tree::default() }
}

/// Random trees, sizes and events; after each step what must always hold does.
/// (Others with `DFV_SEED=` any number.)
#[test]
fn nothing_stops_it() {
    let mut d = Dice(std::env::var("DFV_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(0x9e37_79b9_7f4a_7c15));
    let mut steps = 0;
    let mut changes = [0; 8];
    let mut buf = BackBuffer::new(300, 200).unwrap();
    for round in 0..2_000 {
        let mut t = random_tree(&mut d);
        let mut style = Style::dark(96);
        // (The system's font is slower: some of the trees.)
        let font = |style: &Style| fonts(style).swap_remove((round % 20 == 0 && cfg!(windows)) as usize).1;
        let mut letters: Box<dyn Letters> = Box::new(BoxFont::new(&style));
        let mut area = Rect::default();
        let mut stale = false;
        for step in 0..60 {
            steps += 1;
            if step == 0 || d.one(if round % 20 == 0 { 30 } else { 6 }) {
                style = at(d.of(&[96, 144, 192, 0, 960]), d.of(&[1.0, 1.5, 2.25, 0.0, f64::NAN]));
                letters = if round % 20 == 0 { font(&style) } else { Box::new(BoxFont::new(&style)) };
                let of = |d: &mut Dice| d.of(&[0, 1, 2, 7, 30, 90, 200, 357, 1500, -40]);
                let (w, h) = if d.one(2) { (357, 500) } else { (of(&mut d), of(&mut d)) };
                area = Rect { x: d.below(200) as i32 - 60, y: d.below(200) as i32 - 60, w, h };
                layout::place(&mut t, area, &style, &*letters);
                stale = false;
            }
            let any = if t.nodes.is_empty() { 0 } else { t.nodes[d.below(t.nodes.len())].id };
            let (x, y) = if d.one(2) && t.index(any).is_some() {
                middle(&t, any)
            } else if d.one(20) { (d.next() as i32, d.next() as i32) } else { (area.x + d.below(260) as i32, area.y + d.below(260) as i32) };
            let out = match d.below(25) {
                0..=4 => focus::pointer(&mut t, &style, &*letters, d.of(&[Pointer::Press, Pointer::Release, Pointer::Move, Pointer::DoubleClick]), x, y),
                5..=13 => {
                    let some = [Key::Tab, Key::Char(' '), Key::Enter, Key::Left, Key::Right, Key::Up, Key::Down, Key::PageUp, Key::PageDown, Key::Home, Key::End, Key::Backspace, Key::Delete, Key::Escape, Key::F11];
                    let key = if d.one(2) { d.of(&some) } else { Key::Char(random_letter(&mut d)) };
                    let new = d.one(9).then(|| random_text(&mut d));
                    let (key, ctrl) = if new.is_some() { (Key::Char('v'), true) } else { (key, d.one(5)) };
                    focus::key(&mut t, &style, &*letters, key, Mods { shift: d.one(3), ctrl }, d.one(5), &|| new.clone())
                }
                14 => focus::again(&mut t, &style, &*letters, x, y),
                15 | 16 => focus::wheel(&mut t, &style, x, y, d.of(&[120, -120, 7, i32::MIN, i32::MAX])),
                17 => {
                    focus::cancel(&mut t);
                    focus::leave(&mut t)
                }
                18 => {
                    t.scroll_to(d.next() as i32);
                    Vec::new()
                }
                19..=22 => {
                    let mut out = focus::pointer(&mut t, &style, &*letters, Pointer::Press, x, y);
                    out.extend(focus::pointer(&mut t, &style, &*letters, Pointer::Release, x, y));
                    assert!(t.part.is_none() && (t.active.is_none() || t.open().is_some()), "nothing is held any more: {:?}, {:?}, {:?}", t.part, t.active, t.list);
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
                        // (It lays the panel out then, or does so later.)
                        stale = d.one(2);
                        if !stale {
                            layout::place(&mut t, area, &style, &*letters);
                        }
                    }
                    Vec::new()
                }
            };
            for c in out {
                let (kind, id) = match c {
                    Change::Look => continue,
                    Change::Pressed(id) => (0, id),
                    Change::Ticked(id, _) => (1, id),
                    Change::Chosen(id, _) => (2, id),
                    Change::Number(id, _) => (3, id),
                    Change::Slid(id, _) => (4, id),
                    Change::Typed(id) => (5, id),
                };
                changes[kind] += 1;
                let i = t.index(id).expect("a node that is there");
                // (Of two of a name the change can be about the other.)
                if t.nodes.iter().filter(|n| n.id == id).count() > 1 {
                    continue;
                }
                // (What was typed counts also when its node was switched off since.)
                assert!(t.nodes[i].acts() && (t.usable(i) || matches!(kind, 3 | 5)), "{c:?} of {:?}", t.nodes[i]);
                match (&t.nodes[i].control, c) {
                    (Control::Radio { on }, _) => {
                        changes[6] += 1;
                        let all = super::button::radios(&t, i).filter(|&k| t.nodes[k].control == Control::Radio { on: true }).count();
                        assert!(*on && all == 1);
                    }
                    (Control::Combo { items, chosen, text, typed, .. }, Change::Chosen(_, k)) => {
                        assert!(*chosen == Some(k) && k < items.len() && (!typed || *text == items[k]));
                    }
                    (Control::Combo { typed, .. }, Change::Typed(_)) => assert!(typed),
                    // The node says what was told, within its limits if there are any.
                    (Control::Number { value, text, min, max, decimals, live, .. }, Change::Number(_, v)) => {
                        // (While it is typed it is shown as it is typed.)
                        let shown = *text == edit::shown(v, *decimals) || *live && t.typed && text.parse() == Ok(v);
                        assert!(v.to_bits() == value.to_bits() && shown, "{c:?}: {text}");
                        assert!(!(min <= max) || v >= *min && v <= *max, "{v} in {min} to {max}");
                    }
                    (Control::Slider { value, min, max }, Change::Slid(_, v)) => assert!(v == *value && v >= *min && (min > max || v <= *max)),
                    (Control::Button | Control::Tick { .. } | Control::Group { .. } | Control::Field { .. }, _) => {}
                    other => panic!("{other:?}"),
                }
            }
            assert!(stale || t.list.is_none() || t.open().is_some() && t.focus == t.active, "a list that is lost: {:?} of {:?}", t.list, t.active);
            assert!(t.scroll >= 0 && t.scroll <= (t.height - t.view.h).max(0));
            let within = |at: usize| text(&t).is_char_boundary(at);
            assert!(stale || within(t.caret.0) && within(t.caret.1), "the caret at {:?} in {:?}", t.caret, text(&t));
            assert!(text(&t).contains(edit::selected(&t)));
            // The caret is drawn within its field.
            let mut seen = t.clone();
            edit::follow(&mut seen, &style, &*letters);
            if let Some(n) = t.focus.and_then(|id| t.node(id)).filter(|_| !stale && !text(&t).is_empty()) {
                let behind = if matches!(n.control, Control::Field { .. }) { layout::FIELD_PAD } else { layout::ARROWS };
                let room = (n.rect.w - style.px(layout::FIELD_PAD) - style.px(behind)).max(0);
                let at = letters.width(&text(&t)[..seen.caret.1]) - seen.slid;
                assert!((0..=room).contains(&at), "the caret at {at} of {room} in {n:?}");
            }
            changes[7] += (edit::selected(&t).len() > 1) as usize;
            if d.one(4) {
                paint::draw(&t, area, &style, &mut *letters, &mut buf);
                tip::draw(&t, any, Rect { x: 0, y: 0, w: 300, h: 200 }, &style, &mut *letters, &mut buf);
            }
        }
    }
    assert!(steps >= 120_000 && changes.iter().all(|&n| n > 100), "{steps} steps, {changes:?}");
    println!("{steps} steps, {changes:?}");
}

// ------------------------------------------------------------------ how long, and to look at

/// In a fresh process the first draw of the panel, which has a slider here too
/// (the font, the layout, the drawing), then after a change all of it again, and
/// only what changed: `DFV_DPI=192 (the test program) how_long --ignored --nocapture`.
#[test]
#[ignore = "a measurement: bench it in fresh processes"]
fn how_long() {
    let of = |name: &str, or: f64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
    let style = at(of("DFV_DPI", 96.0) as u32, of("DFV_TEXT", 1.0));
    let mut t = panel();
    let slider = t.nodes.len() as Id + 1000;
    t.nodes.push(Node { inside: t.index(70), grow: true, ..Node::new(slider, Control::Slider { value: 90, min: 1, max: 100 }, "") });
    // (As many formats as there are to save in, about.)
    let formats: Vec<String> = (0..25).map(|k| format!("JPEG {}000 (lossless)", k + 1)).collect();
    t.node_mut(FORMAT).unwrap().control = Control::Combo { items: formats, chosen: Some(0), text: String::new(), typed: false };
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
    let median = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    let mut times = [Vec::new(), Vec::new()];
    for k in 0..31 {
        t.hot = Some([LARGEST, CENTRE][k % 2]);
        let t0 = std::time::Instant::now();
        layout::place(&mut t, area, &style, &letters);
        times[0].push(ms(t0));
        paint::draw(&t, area, &style, &mut letters, &mut buf);
        times[1].push(ms(t0));
    }
    let [placed, again] = times.map(|mut v| median(&mut v));
    print!("PANEL first {first:.3} font {font:.3} layout {layout:.3} again {again:.3} its_layout {placed:.3}");
    // A key, and what it changed drawn: a number and a slider step, a letter is
    // typed, a drop-down goes on, and in an open one the next row is picked.
    let pairs = [
        ("button", LARGEST, Key::Char(' '), Key::Char(' ')),
        ("number", ANGLE, Key::Up, Key::Down),
        ("field", WIDTH, Key::Char('8'), Key::Backspace),
        ("list", FORMAT, Key::Down, Key::Up),
        ("slider", slider, Key::Left, Key::Right),
        ("open_list", FORMAT, Key::Down, Key::Up),
    ];
    for (name, id, one, other) in pairs {
        focus::give(&mut t, Some(id), true);
        if name == "open_list" {
            press(&mut t, Key::Enter, NONE);
        }
        let mut times = Vec::new();
        for k in 0..31 {
            let t0 = std::time::Instant::now();
            let row = |t: &Tree| t.list.and_then(|l| combo::place(t, l.pick, &style, &letters));
            let before = row(&t);
            let out = focus::key(&mut t, &style, &letters, if k % 2 == 0 { one } else { other }, NONE, false, &|| None);
            let node = paint::area_of(&t, t.index(id).unwrap(), &style);
            for area in [before.unwrap_or(node)].into_iter().chain(row(&t)) {
                paint::draw(&t, area, &style, &mut letters, &mut buf);
            }
            times.push(ms(t0));
            assert_eq!(out.len(), 1);
        }
        print!(" {name} {:.3}", median(&mut times));
    }
    // And the open list as a whole, as when it is scrolled.
    let mut times = Vec::new();
    for _ in 0..31 {
        let t0 = std::time::Instant::now();
        let list = combo::place(&t, None, &style, &letters).unwrap();
        paint::draw(&t, list, &style, &mut letters, &mut buf);
        times.push(ms(t0));
    }
    println!(" all_of_it {:.3}", median(&mut times));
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
        for (what, (buf, r)) in [("states", states(&style, &mut letters)), ("open", sheet(&style, &mut letters))] {
            save(&buf, r, format!("{what}_{name}.png"));
        }
        (t.focus, t.hot, t.active, t.list) = (Some(SCREEN), None, Some(SCREEN), Some(List { pick: Some(2), ..List::default() }));
        save(&drawn(&t, area, &style, &mut letters), area, format!("list_{name}.png"));
    }
}
