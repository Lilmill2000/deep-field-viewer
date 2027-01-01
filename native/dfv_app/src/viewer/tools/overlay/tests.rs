//! The crop box in the window against 1.1.0's canvas: `tables/overlay.txt` is
//! what that made of some thousand presses, moves, wheel turns and keys, and
//! `overlay/qt_*.png` how it draws the box (both by `tables/make_overlay.py`).
//! `overlay/{name}.png` is how it is drawn here, the same on every system. After a
//! change that is meant to be seen, `DFV_KEEP_SHOTS=1 cargo test tools::overlay`
//! writes them anew; look at them before they are committed.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;

use super::super::slot::Want;
use super::*;

const NONE: Mods = Mods { shift: false, ctrl: false };

fn table() -> impl Iterator<Item = &'static str> {
    include_str!("../tables/overlay.txt").lines()
}

/// A window whose canvas doesn't begin at its corner.
fn place(w: i32, h: i32, view: View, dpi: u32) -> Place {
    Place { canvas: Rect { x: 17, y: 31, w, h }, view, dpi }
}

fn zoomed(zoom: f64, cx: f64, cy: f64) -> View {
    View { zoom, cx, cy, fitted: false }
}

fn state(o: &Overlay) -> [f64; 5] {
    o.crop.as_ref().map_or([0.0; 5], |b| [b.cx, b.cy, b.w, b.h, b.angle])
}

fn hit_name(o: &Overlay, at: &Place, x: f64, y: f64) -> &'static str {
    match o.hit(at, x, y) {
        None => "-",
        Some(Part::Handle) => "rotate",
        Some(Part::Inside) => "move",
        Some(Part::Side(g)) => {
            let names = [(-1, -1, "nw"), (1, -1, "ne"), (1, 1, "se"), (-1, 1, "sw"), (0, -1, "n"), (1, 0, "e"), (0, 1, "s"), (-1, 0, "w")];
            names.into_iter().find(|n| (n.0 as f64, n.1 as f64) == g).unwrap().2
        }
    }
}

fn cursor_name(c: Option<Cursor>) -> &'static str {
    match c {
        None => "arrow",
        Some(Cursor::Hand) => "hand",
        Some(Cursor::Move) => "move",
        Some(Cursor::SizeNwSe) => "nwse",
        Some(Cursor::SizeNeSw) => "nesw",
        Some(Cursor::SizeVertical) => "vertical",
        Some(Cursor::SizeHorizontal) => "horizontal",
        Some(Cursor::Cross) => "cross",
        Some(other) => panic!("{other:?}"),
    }
}

/// The whole script, at 96 dpi with 1.1.0's own numbers, and with all lengths of
/// the window half as long again and twice as long at 144 and 192.
#[test]
fn as_1_1_0_does() {
    for dpi in [96, 144, 192] {
        let k = dpi as f64 / 96.0;
        let mut o = Overlay::default();
        let mut at = place(0, 0, View::default(), dpi);
        let (mut steps, mut worst) = ([0; 3], 0f64);
        for (n, line) in table().enumerate().filter(|(_, l)| !l.starts_with("shot")) {
            let (did, want) = line.split_once(" = ").unwrap_or((line, ""));
            let words: Vec<&str> = did.split_whitespace().collect();
            let want: Vec<&str> = want.split_whitespace().collect();
            let a = |i: usize| words[i].parse::<f64>().unwrap();
            let on = |i: usize| words[i] == "1";
            let (left, top) = (at.canvas.x as f64, at.canvas.y as f64);
            let at_xy = || (left + a(1) * k, top + a(2) * k);
            // What it says before the box's numbers, and whether these follow.
            let (mut says, mut boxed) = (Vec::new(), true);
            match words[0] {
                "open" => {
                    let shape = words[5].parse().ok();
                    (at.canvas.w, at.canvas.h) = ((a(3) * k) as i32, (a(4) * k) as i32);
                    o.crop = Some(CropBox::new(a(1) as u32, a(2) as u32, shape));
                    o.locked = false;
                    o.release();
                    boxed = false;
                }
                "view" => {
                    at.view = zoomed(a(1) * k, a(2), a(3));
                    boxed = false;
                }
                "lock" => {
                    o.locked = on(1);
                    boxed = false;
                }
                "gone" => {
                    o.crop = None;
                    boxed = false;
                }
                "put" => {}
                "turn" => o.crop.as_mut().unwrap().set_angle(a(1), None),
                "shape" => o.crop.as_mut().unwrap().set_aspect(words[1].parse().ok()),
                "at" => {
                    let (x, y) = at_xy();
                    says = vec![hit_name(&o, &at, x, y), cursor_name(o.cursor(&at, x, y))];
                    boxed = false;
                }
                "press" => {
                    let (x, y) = at_xy();
                    let hit = hit_name(&o, &at, x, y);
                    // (The picture is held then, and the shape is the viewer's.)
                    let held = o.press(&at, x, y);
                    assert_eq!(held, hit != "-");
                    says = vec![hit, if held { cursor_name(o.cursor(&at, x, y)) } else { "grab" }];
                    boxed = false;
                }
                "to" => {
                    let (x, y) = at_xy();
                    let was = o.held();
                    o.drag(&at, x, y, on(3));
                    // (1.1.0 forgets the shape until the next move when the box
                    // isn't free any more. Here it has the one of what is there.)
                    let edge_lost = was && !o.held() && !o.locked && o.crop.is_some();
                    says = vec![if edge_lost { "arrow" } else { cursor_name(o.cursor(&at, x, y)) }];
                }
                "up" => {
                    o.release();
                    boxed = false;
                }
                "double" => {
                    let (x, y) = at_xy();
                    says = vec![hit_name(&o, &at, x, y)];
                    boxed = false;
                }
                "wheel" => says = vec![["0", "1"][o.wheel(a(3) as i32, Mods { shift: on(4), ctrl: on(5) }) as usize]],
                "key" => {
                    let key = match words[1] {
                        "left" => Key::Left,
                        "right" => Key::Right,
                        "up" => Key::Up,
                        "down" => Key::Down,
                        c => Key::Char(c.chars().next().unwrap()),
                    };
                    says = vec![["0", "1"][o.key(&at, key, on(2)) as usize]];
                }
                _ => panic!("line {}: {line}", n + 1),
            }
            assert_eq!(says, want[..says.len()], "line {}: {line}, at {dpi} dpi", n + 1);
            let numbers: Vec<f64> = want[says.len()..].iter().map(|w| w.parse().unwrap()).collect();
            assert_eq!(numbers.len(), if boxed { 5 } else { 0 }, "line {}: {line}", n + 1);
            if words[0] != "put" {
                for (g, w) in state(&o).iter().zip(&numbers) {
                    worst = worst.max((g - w).abs());
                    assert!((g - w).abs() <= 1e-6, "line {}: {line}: got {:?}, at {dpi} dpi", n + 1, state(&o));
                }
            }
            if let (Some(b), true) = (&mut o.crop, boxed) {
                // The next line starts from this one's numbers.
                (b.cx, b.cy, b.w, b.h, b.angle) = (numbers[0], numbers[1], numbers[2], numbers[3], numbers[4]);
                if b.free {
                    b.aspect = b.w / b.h;
                }
            }
            steps[0] += !["open", "view", "put", "lock", "gone"].contains(&words[0]) as u32;
            steps[1] += (boxed && o.crop.as_ref().is_some_and(|b| !is_level(b.angle))) as u32;
            steps[2] += (boxed && o.crop.as_ref().is_some_and(|b| b.free)) as u32;
        }
        println!("{dpi} dpi: {steps:?} steps, turned and free; at most {worst:.1e} from 1.1.0's box");
        assert!(steps[0] >= 4000 && steps[1] >= 1000 && steps[2] >= 1000);
    }
}

/// The drags and turns of `tables/cropbox.txt` done with the pointer: the same
/// numbers as there.
#[test]
fn drags_give_the_crop_boxs_numbers() {
    let mut o = Overlay::default();
    let mut at = place(900, 640, View::default(), 96);
    let (mut grip, mut middle) = ((0.0, 0.0), (0.0, 0.0));
    let (mut steps, mut worst) = (0, 0f64);
    for (n, line) in include_str!("../tables/cropbox.txt").lines().enumerate() {
        let (did, want) = line.split_once("= ").unwrap_or((line, ""));
        let mut words = did.split_whitespace();
        let what = words.next().unwrap();
        let arg: Vec<Option<f64>> = words.map(|w| w.parse().ok()).collect();
        let a = |i: usize| arg[i].unwrap();
        if what == "new" {
            o.crop = Some(CropBox::new(a(0) as u32, a(1) as u32, arg[2]));
            continue;
        }
        let mut b = o.crop.clone().unwrap();
        if what == "grab" || what == "move" {
            // So near that no part of the box is over another.
            at.view = zoomed(150.0 / b.w.min(b.h), b.cx, b.cy);
            middle = (b.cx, b.cy);
            o.release();
        }
        match what {
            "grab" => {
                grip = (a(0), a(1));
                continue;
            }
            "to" => {
                if !o.held() {
                    let (x, y) = b.point(grip);
                    let (x, y) = at.to_window(x, y);
                    assert!(o.hit(&at, x, y) == Some(Part::Side(grip)) && o.press(&at, x, y));
                }
                let (x, y) = at.to_window(a(0), a(1));
                o.drag(&at, x, y, false);
            }
            "hold" => {
                if !o.held() {
                    let look = o.look(&at).unwrap();
                    let (x, y) = look.point(0.0, look.handle);
                    assert!(o.hit(&at, x, y) == Some(Part::Handle) && o.press(&at, x, y));
                }
                // The pointer as far round as the handle is to go.
                let (s, c) = (a(0) - 90.0).to_radians().sin_cos();
                let (x, y) = at.to_window(middle.0, middle.1);
                o.drag(&at, x + 300.0 * c, y + 300.0 * s, a(0) % 15.0 == 0.0);
            }
            "move" => {
                let (x, y) = at.to_window(b.cx, b.cy);
                assert!(o.hit(&at, x, y) == Some(Part::Inside) && o.press(&at, x, y));
                let (x, y) = at.to_window(a(0), a(1));
                o.drag(&at, x, y, false);
                o.release();
            }
            "turn" => o.crop.as_mut().unwrap().set_angle(a(0), None),
            "size" => o.crop.as_mut().unwrap().place(b.cx, b.cy, b.w * a(0)),
            "shape" => o.crop.as_mut().unwrap().set_aspect(arg[0]),
            "largest" => o.crop.as_mut().unwrap().largest(),
            "centre" => o.crop.as_mut().unwrap().centre(),
            _ => continue,
        }
        let want: Vec<f64> = want.split_whitespace().map(|w| w.parse().unwrap()).collect();
        for (g, w) in state(&o).iter().zip(&want) {
            worst = worst.max((g - w).abs());
            assert!((g - w).abs() <= 1e-6, "line {}: {line}: got {:?}", n + 1, state(&o));
        }
        steps += ["to", "hold", "move"].contains(&what) as u32;
        b = o.crop.take().unwrap();
        (b.cx, b.cy, b.w, b.h, b.angle) = (want[0], want[1], want[2], want[3], want[4]);
        if b.free {
            b.aspect = b.w / b.h;
        }
        o.crop = Some(b);
    }
    println!("{steps} drags and turns, at most {worst:.1e} from the table's");
    assert!(steps >= 4000);
}

/// The keys push a free box from its place while a corner is held: it stays in
/// the picture (1.1.0's could leave it).
#[test]
fn a_key_while_a_corner_is_held() {
    let mut o = Overlay { crop: Some(CropBox::new(900, 600, None)), ..Default::default() };
    let at = place(900, 600, zoomed(1.0, 450.0, 300.0), 96);
    let (left, top) = (at.canvas.x as f64, at.canvas.y as f64);
    assert!(o.press(&at, left + 900.0, top + 600.0));
    o.drag(&at, left + 500.0, top + 400.0, false);
    for key in ["]", "}", "]"] {
        assert!(o.key(&at, Key::Char(key.chars().next().unwrap()), false));
    }
    assert!(o.key(&at, Key::Right, true) && o.held());
    o.drag(&at, left + 2000.0, top + 2000.0, false);
    let b = o.crop.as_ref().unwrap();
    let out = |v: f64, size: f64| (-v).max(v - size);
    assert!(CORNERS.iter().map(|&g| b.point(g)).all(|(x, y)| out(x, 900.0).max(out(y, 600.0)) < 2.1e-6), "{b:?}");
    assert!(b.w > 480.0 && b.angle > 1.0, "{b:?}");
}

/// Eight eighths of a notch are a notch, and turning back starts anew.
#[test]
fn a_touchpads_small_steps() {
    let mut o = Overlay { crop: Some(CropBox::new(6000, 4000, Some(1.0))), ..Default::default() };
    let ctrl = Mods { ctrl: true, ..NONE };
    let shift = Mods { shift: true, ..NONE };
    let mut angles = Vec::new();
    for delta in [15, 15, 15, 15, 15, 15, 15, 15, 105, -15, -105, 240] {
        assert!(o.wheel(delta, ctrl));
        angles.push(state(&o)[4]);
    }
    assert_eq!(angles, [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5, 0.5, 0.0, 1.0]);
    let w = state(&o)[2];
    assert!(o.wheel(60, shift) && state(&o)[2] == w && o.wheel(60, shift));
    assert_eq!(state(&o)[2], w * 0.95);
    // Without a key held, and while a save runs, the wheel is the picture's.
    assert!(!o.wheel(120, NONE));
    o.locked = true;
    assert!(!o.wheel(120, shift) && !o.wheel(120, ctrl) && !o.key(&place(9, 9, View::default(), 96), Key::Left, false));
}

/// Where the box is too small for something of it, at every scaling.
#[test]
fn what_has_no_room() {
    for dpi in [96, 144, 192] {
        let k = dpi as f64 / 96.0;
        // A box over all of a picture that is `w` x `h` pixels at 96 dpi, in a
        // window that has no room above it.
        let of = |w: u32, h: u32, safe: f64| {
            let b = CropBox::new(w, h, None);
            let o = Overlay { crop: Some(b), safe: Some((safe, safe)), ..Default::default() };
            let canvas = ((w as f64 * k) as i32, (h as f64 * k) as i32);
            let at = place(canvas.0, canvas.1, zoomed(k, w as f64 / 2.0, h as f64 / 2.0), dpi);
            o.look(&at).unwrap()
        };
        // The turn handle: 28 px in from the top edge, or three tenths of the height.
        for (h, inside) in [(200, 28.0), (100, 28.0), (90, 27.0), (40, 12.0)] {
            let look = of(300, h, 0.9);
            assert!((look.handle - (inside - h as f64 / 2.0) * k).abs() < 1e-9, "{h}: {look:?}");
        }
        // The same at each side of the canvas: its middle is 7 px from it or more.
        for (angle, to) in [(0.0, (0.0, -1.0)), (90.0, (1.0, 0.0)), (180.0, (0.0, 1.0)), (-90.0, (-1.0, 0.0))] {
            for (gap, inside) in [(7.5, false), (6.5, true)] {
                let mut b = CropBox::new(400, 300, None);
                (b.cx, b.cy, b.w, b.h, b.angle) = (200.0, 150.0, 120.0, 100.0, angle);
                let out = gap + 50.0 + 28.0;
                let view = zoomed(k, 200.0 - to.0 * (200.0 - out), 150.0 - to.1 * (150.0 - out));
                let o = Overlay { crop: Some(b), ..Default::default() };
                let look = o.look(&place((400.0 * k) as i32, (300.0 * k) as i32, view, dpi)).unwrap();
                let want = if inside { -22.0 } else { -78.0 };
                assert!((look.handle - want * k).abs() < 1e-9, "{angle} degrees, {gap} px, {dpi} dpi: {look:?}");
            }
        }
        // The trim line: only where it is 2 px or more from the outline.
        assert!(of(300, 200, 0.986).trim.is_some() && of(300, 200, 0.987).trim.is_none());
    }
}

/// Through the window's eyes: what is taken, and what goes on to the viewer.
#[test]
fn as_a_tool_in_the_window() {
    let mut o = Overlay { crop: Some(CropBox::new(300, 200, Some(1.0))), ..Default::default() };
    let shown = Shown { canvas: Rect { x: 0, y: 31, w: 900, h: 640 }, view: zoomed(1.0, 150.0, 100.0), width: 300, height: 200, dpi: 96, ..Default::default() };
    let mut desk = Desk::of_test(shown);
    // The pieces it wants drawn again, as one; None: none.
    let redrawn = |desk: &mut Desk| {
        let parts = std::mem::take(&mut desk.wants).into_iter().map(|w| if let Want::Redraw(r) = w { r } else { panic!() });
        parts.reduce(|a, b| {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            Rect { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }
        })
    };
    let tool: &mut dyn Tool = &mut o;
    // The box is (350, 251) to (550, 451); nothing is outside it.
    let outside = (200, 300);
    let (what, press, release) = (Pointer::Move, Pointer::Press, Pointer::Release);
    assert_eq!(tool.pointer(what, 450, 350, NONE, &mut desk), Took::No);
    assert_eq!(tool.cursor(450, 350, &shown), Some(Cursor::Move));
    assert_eq!(tool.cursor(outside.0, outside.1, &shown), None);
    for p in [press, Pointer::DoubleClick, what, release] {
        assert_eq!(tool.pointer(p, outside.0, outside.1, NONE, &mut desk), Took::No, "{p:?}");
    }
    assert_eq!(tool.pointer(press, 450, 350, NONE, &mut desk), Took::Yes);
    assert_eq!(tool.pointer(what, 450, 350, NONE, &mut desk), Took::Yes, "not moved: nothing to draw");
    assert_eq!(redrawn(&mut desk), None);
    assert_eq!(tool.pointer(what, 440, 390, NONE, &mut desk), Took::Yes);
    let part = redrawn(&mut desk).unwrap();
    // (The box can't go down. Its left side was at 350 and is at 340 now.)
    assert!(part.x < 336 && part.x > 325 && part.y > 200 && part.x + part.w > 554 && part.x + part.w < 565, "{part:?}");
    assert_eq!(tool.cursor(outside.0, outside.1, &shown), Some(Cursor::Move), "held");
    assert_eq!(tool.pointer(release, 440, 390, NONE, &mut desk), Took::Yes);
    assert_eq!(tool.pointer(what, 400, 360, NONE, &mut desk), Took::No, "let go of");
    // The second press of a double click takes hold of it too.
    assert_eq!(tool.pointer(Pointer::DoubleClick, 340, 251, NONE, &mut desk), Took::Yes);
    assert_eq!(tool.pointer(what, 360, 270, NONE, &mut desk), Took::Yes);
    assert!(redrawn(&mut desk).is_some() && tool.hides_arrows());
    assert_eq!(tool.pointer(release, 360, 270, NONE, &mut desk), Took::Yes);
    assert_eq!((tool.wheel(450, 350, 120, NONE, &mut desk), redrawn(&mut desk)), (Took::No, None));
    assert_eq!(tool.wheel(450, 350, 120, Mods { shift: true, ctrl: false }, &mut desk), Took::Yes);
    assert!(redrawn(&mut desk).is_some());
    assert_eq!(tool.key(Key::Left, NONE, false, &mut desk), Took::Yes);
    assert!(redrawn(&mut desk).is_some());
    assert_eq!(tool.key(Key::Char('c'), NONE, false, &mut desk), Took::No);
    assert_eq!(tool.key(Key::Escape, NONE, false, &mut desk), Took::No);
    // The system takes the pointer away, or another picture comes: let go of.
    for news in [News::Lost, News::Picture] {
        assert_eq!(tool.pointer(press, 450, 350, NONE, &mut desk), Took::Yes);
        tool.news(news, &mut desk);
        assert_eq!(tool.pointer(what, 460, 350, NONE, &mut desk), Took::No);
    }
    assert!(o.crop.as_ref().unwrap().w < 200.0);
}

// ------------------------------------------------------------------ pixels

fn read_png(file: &Path) -> Option<((usize, usize), Vec<u8>)> {
    let data = std::fs::read(file).ok()?;
    let head = dfv_core::api::png_probe(&data).ok()?;
    let (w, h) = (head.width as usize, head.height as usize);
    let mut rgb = vec![0; w * h * 3];
    let got = dfv_core::api::png_decode(&data, &mut rgb, w * 3, w as u32, h as u32, [0; 3], 1, 0, &AtomicI32::new(0), &mut |_, _| false);
    got.is_ok().then_some(((w, h), rgb))
}

fn write_png(file: &Path, (w, h): (usize, usize), rgb: &[u8]) {
    let mut out = Vec::new();
    // (Filter 0, zlib at its hardest: the smallest for so few colours.)
    dfv_core::api::png_write(&mut out, rgb, w * 3, w as u32, h as u32, None, 0.0, 0, 2, 9, h as u32, 1, &AtomicI32::new(0)).unwrap();
    std::fs::write(file, out).unwrap();
}

fn rgb(buf: &BackBuffer, r: Rect) -> Vec<u8> {
    buf.copy_rect(r).chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect()
}

/// The `shot` lines of the table: their names, the box and where it is.
fn shots() -> Vec<(&'static str, Overlay, Place)> {
    let shot = |line: &'static str| {
        let words: Vec<&str> = line.split_whitespace().collect();
        let a = |i: usize| words[i].parse::<f64>().unwrap();
        let k = a(2);
        let mut b = CropBox::new(a(12) as u32, a(13) as u32, None);
        (b.cx, b.cy, b.w, b.h, b.angle, b.free) = (a(14), a(15), a(16), a(17), a(18), words[11] == "1");
        b.aspect = b.w / b.h;
        let safe = Some((a(9), a(10))).filter(|s| s.0 > 0.0);
        let o = Overlay { crop: Some(b), thirds: words[8] == "1", safe, ..Default::default() };
        let at = place((a(3) * k) as i32, (a(4) * k) as i32, zoomed(a(5), a(6), a(7)), (96.0 * k) as u32);
        (words[1], o, at)
    };
    table().filter(|l| l.starts_with("shot")).map(shot).collect()
}

/// The box drawn over one colour, with a frame around the canvas that must stay.
fn drawn(o: &Overlay, at: &Place) -> BackBuffer {
    const EDGE: [u8; 3] = [255, 0, 255];
    let c = at.canvas;
    let mut buf = BackBuffer::new(c.x + c.w + 9, c.y + c.h + 9).unwrap();
    let whole = Rect { x: 0, y: 0, w: buf.w, h: buf.h };
    buf.fill(whole, EDGE);
    buf.fill(c, [90, 100, 110]);
    o.draw_part(at, &mut buf, whole);
    let row = buf.stride() / 4;
    for (i, p) in buf.pixels().chunks_exact(4).enumerate() {
        let (x, y) = ((i % row) as i32, (i / row) as i32);
        let inside = x >= c.x && x < c.x + c.w && y >= c.y && y < c.y + c.h;
        assert!(inside || p[..3] == EDGE, "({x}, {y})");
        assert_eq!(p[3], 0);
    }
    buf
}

/// At three zooms, level and turned, free, with every line, and at 144 and 192 dpi.
#[test]
fn its_pixels() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/viewer/tools/overlay");
    let mut wrong = Vec::new();
    for (name, o, at) in shots() {
        let (now, size) = (rgb(&drawn(&o, &at), at.canvas), (at.canvas.w as usize, at.canvas.h as usize));
        let file = dir.join(format!("{name}.png"));
        if std::env::var_os("DFV_KEEP_SHOTS").is_some() {
            write_png(&file, size, &now);
        } else if read_png(&file) != Some((size, now.clone())) {
            let to = std::env::temp_dir().join(format!("dfv-overlay-{name}.png"));
            write_png(&to, size, &now);
            wrong.push(to);
        }
    }
    assert!(wrong.is_empty(), "not as they are kept: {wrong:?}");
}

/// Each pixel of 1.1.0's drawing is here within a pixel of its place, and the
/// other way round. (Not the ends of the trim line's dashes: at 96 dpi Qt begins
/// each side at a whole pixel, so by the last side they are up to two apart.)
#[test]
fn where_1_1_0_draws_it() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/viewer/tools/overlay");
    for (name, o, at) in shots() {
        let (size, theirs) = read_png(&dir.join(format!("qt_{name}.png"))).unwrap();
        assert_eq!(size, (at.canvas.w as usize, at.canvas.h as usize));
        let ours = rgb(&drawn(&o, &at), at.canvas);
        let (w, h) = size;
        // How far pixel (x, y) of `a` is from the likest pixel of `b` around it.
        let far = |a: &[u8], b: &[u8], x: usize, y: usize| {
            let p = &a[(y * w + x) * 3..][..3];
            let near = |by: usize| {
                let rows = y.saturating_sub(by)..(y + by + 1).min(h);
                rows.flat_map(move |v| (x.saturating_sub(by)..(x + by + 1).min(w)).map(move |u| &b[(v * w + u) * 3..][..3]))
            };
            // (Only amber has more red than blue here.)
            if p[0] > p[2] {
                return if near(2).any(|q| q[0] > q[2]) { 0 } else { 255 };
            }
            near(1).map(|q| p.iter().zip(q).map(|(p, q)| p.abs_diff(*q)).max().unwrap()).min().unwrap()
        };
        // The farthest, and how many are clearly off: one missing thirds line, the
        // faintest of all here, is hundreds.
        let off = |a: &[u8], b: &[u8]| {
            let all = (0..w * h).map(|i| (far(a, b, i % w, i / w), i % w, i / w));
            (all.clone().max().unwrap(), all.filter(|f| f.0 > 25).count())
        };
        let (one, other) = (off(&theirs, &ours), off(&ours, &theirs));
        let same = ours.iter().zip(&theirs).filter(|(a, b)| a.abs_diff(**b) > 2).count() as f64 / ours.len() as f64;
        println!("{name}: {:.2}% of the pixels differ by more than 2; within a pixel: {one:?} {other:?}", same * 100.0);
        assert!(one.0 .0 <= 64 && other.0 .0 <= 64 && one.1.max(other.1) <= 20, "{name}: {one:?} {other:?}");
    }
}

/// A shaded stretch is what `paint` makes of it, for every byte.
#[test]
fn shade_is_paint() {
    let every = |b: u32| b as u8;
    let mut fast: Vec<u8> = (0..1024).map(every).collect();
    let mut slow = fast.clone();
    shade(&mut fast);
    let line = Line { u: 0.0, v: 0.0, right: (1.0, 0.0) };
    Row { line, x: 0, pixels: &mut slow }.paint(0..256, BLACK, SHADE, |_| 1.0);
    for (i, (f, s)) in fast.iter().zip(&slow).enumerate().filter(|(i, _)| i % 4 != 3) {
        assert_eq!(f, s, "{i}");
        assert_eq!(*f as f64, ((i % 256) as f64 / 3.0).round());
    }
}

// ------------------------------------------------------------------ anything at all

struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        (self.share() * n as f64) as usize
    }

    /// 0 to 1.
    fn share(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    /// From -1 to 1, now and then far beyond.
    fn around(&mut self) -> f64 {
        (self.share() * 2.0 - 1.0) * if self.below(20) == 0 { 300.0 } else { 1.2 }
    }

    fn of<T: Clone>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())].clone()
    }
}

/// A box, its lines and where it is, of any kind.
fn anything(d: &mut Dice, most: i32) -> (Overlay, Place) {
    let (w, h) = d.of(&[(1, 1), (6000, 4000), (300, 200), (100_000, 1), (1, 900), (29_566, 14_321), (640, 480)]);
    let shape = d.of(&[None, Some(1.5), Some(1.0), Some(0.05)]);
    let mut b = CropBox::new(w, h, shape);
    b.set_angle(d.of(&[0.0, 13.0, 45.0, 90.0, -120.3, 1e-7, 0.01]), None);
    b.place(d.share() * b.sw, d.share() * b.sh, b.w * d.of(&[1.0, 0.7, 0.2]));
    let size = |d: &mut Dice| if d.below(40) == 0 { d.of(&[0, 1, 2, -30]) } else { 1 + d.below(most as usize) as i32 };
    let mut at = place(size(d), size(d), View::default(), d.of(&[96, 144, 192]));
    let fit = (at.canvas.w as f64 / b.sw).min(at.canvas.h as f64 / b.sh).max(1e-4);
    let zoom = d.of(&[fit, fit, fit * 0.6, fit * 2.0, 1.0 / 64.0, 64.0]);
    at.view = zoomed(zoom, b.cx + d.around() * 0.3 * b.w, b.cy + d.around() * 0.3 * b.h);
    let safe = d.of(&[None, None, Some((0.9, 0.8)), Some((-1.0, 0.5)), Some((0.99999, 0.99))]);
    (Overlay { crop: Some(b), thirds: d.below(3) == 0, safe, ..Default::default() }, at)
}

/// Something is done with it that can move, turn, change or end it.
fn step(d: &mut Dice, o: &mut Overlay, at: &Place, xy: &mut (f64, f64)) {
    let c = at.canvas;
    if o.held() && d.below(3) != 0 {
        *xy = (xy.0 + d.around() * 30.0, xy.1 + d.around() * 30.0);
    } else {
        *xy = match (o.look(at), d.below(4)) {
            (Some(l), 0) => l.point(0.0, l.handle),
            (Some(l), 1) => l.point(d.of(&[-1.0, 0.0, 1.0]) * l.half.0, d.of(&[-1.0, 0.0, 1.0]) * l.half.1),
            _ => (c.x as f64 + (d.around() + 1.0) / 2.0 * c.w as f64, c.y as f64 + (d.around() + 1.0) / 2.0 * c.h as f64),
        };
    }
    let (x, y) = *xy;
    let mods = Mods { shift: d.below(2) == 0, ctrl: d.below(3) == 0 };
    match d.below(16) {
        0..=2 => _ = o.press(at, x, y),
        3..=7 => o.drag(at, x, y, mods.shift),
        8 => o.release(),
        9 | 10 => _ = o.wheel(d.of(&[120, -120, 30, -7, 0, i32::MAX, i32::MIN]), mods),
        11..=13 => {
            let keys = [Key::Left, Key::Right, Key::Up, Key::Down, Key::Char('['), Key::Char('{'), Key::Char('}'), Key::Char('ä'), Key::Tab];
            let _ = o.key(at, d.of(&keys), mods.shift);
        }
        14 => match d.below(12) {
            0 => o.crop = None,
            1 => o.locked = !o.locked,
            2 => o.thirds = !o.thirds,
            3 => o.safe = d.of(&[None, Some((0.5, 0.5)), Some((f64::NAN, 0.5)), Some((f64::NEG_INFINITY, 1.0))]),
            _ => {}
        },
        _ => {
            if let Some(b) = &mut o.crop {
                b.set_aspect(d.of(&[None, Some(1.5), Some(0.1)]));
            }
        }
    }
    let _ = (o.hit(at, x, y), o.cursor(at, x, y));
}

/// 200,000 steps, with canvases of no size, boxes larger than the view and far
/// outside it, zooms from 1/64 to 64 and pictures of a single pixel.
#[test]
fn nothing_stops_it() {
    let mut d = Dice(8);
    let mut buf = BackBuffer::new(330, 250).unwrap();
    let (mut drawings, mut sizes) = (0, [0; 3]);
    for round in 0..4000 {
        let (mut o, mut at) = anything(&mut d, 300);
        let mut xy = (0.0, 0.0);
        for _ in 0..50 {
            let before = o.look(&at);
            step(&mut d, &mut o, &at, &mut xy);
            if d.below(30) == 0 {
                at.view.zoom = d.of(&[1.0 / 64.0, 64.0, 1.0, 0.1]);
            }
            let look = o.look(&at);
            for r in changed(before, look, at.canvas) {
                assert!(r.w >= 0 && r.h >= 0 && r == clip(r, at.canvas), "round {round}: {r:?} in {at:?}");
            }
            if let Some(b) = &o.crop {
                assert!(state(&o).iter().all(|v| v.is_finite()) && b.w > 0.0 && b.h > 0.0, "round {round}: {b:?}");
            }
            if d.below(4) == 0 {
                let whole = Rect { x: -5, y: -5, w: 999, h: 999 };
                o.draw_part(&at, &mut buf, whole);
                drawings += 1;
                if let Some(l) = look {
                    let (w, h) = (at.canvas.w as f64, at.canvas.h as f64);
                    sizes[0] += (l.half.0 > w && l.half.1 > h) as u32;
                    sizes[1] += ((l.middle.0 - w).abs() - w > 2.0 * l.half.0.max(l.half.1)) as u32;
                    sizes[2] += (at.canvas.w < 1 || at.canvas.h < 1) as u32;
                }
            }
        }
    }
    println!("{drawings} drawn: {sizes:?} larger than the view, far outside it, without a canvas");
    assert!(drawings > 40_000 && sizes.iter().all(|&n| n > 500), "{sizes:?}");
}

/// Any part drawn alone is as it is in the whole, and what `changed` names is
/// enough: the picture put back there and the box drawn there again gives the
/// same as drawing all anew.
#[test]
fn only_what_changed() {
    let mut d = Dice(5);
    let whole = Rect { x: 0, y: 0, w: 460, h: 360 };
    let mut picture = BackBuffer::new(whole.w, whole.h).unwrap();
    for p in picture.pixels().chunks_exact_mut(4) {
        p[..3].copy_from_slice(&[d.below(256) as u8, d.below(256) as u8, d.below(256) as u8]);
    }
    let copy = |to: &mut BackBuffer, r: Rect| {
        let (pix, stride) = (picture.copy_rect(r), to.stride());
        for (y, row) in pix.chunks_exact((r.w as usize * 4).max(1)).enumerate() {
            let at = (r.y as usize + y) * stride + r.x as usize * 4;
            to.pixels()[at..at + row.len()].copy_from_slice(row);
        }
    };
    let mut buf = BackBuffer::new(whole.w, whole.h).unwrap();
    let mut all = BackBuffer::new(whole.w, whole.h).unwrap();
    let (mut count, mut pieces, mut share) = (0, 0, Vec::new());
    for round in 0..1200 {
        let (mut o, at) = anything(&mut d, 320);
        let mut xy = (0.0, 0.0);
        copy(&mut buf, whole);
        o.draw_part(&at, &mut buf, whole);
        for _ in 0..12 {
            let ((), parts) = o.change(&at, |o| step(&mut d, o, &at, &mut xy));
            pieces = pieces.max(parts.len());
            for &r in &parts {
                copy(&mut buf, r);
                o.draw_part(&at, &mut buf, r);
            }
            copy(&mut all, whole);
            o.draw_part(&at, &mut all, whole);
            assert!(buf.copy_rect(whole) == all.copy_rect(whole), "round {round}: {:?} in {at:?}, {parts:?}", o.look(&at));
            count += !parts.is_empty() as u32;
            if !o.thirds && o.safe.is_none() && at.canvas.w.min(at.canvas.h) > 200 {
                let size: i64 = parts.iter().map(|r| r.w as i64 * r.h as i64).sum();
                share.push(size as f64 / (at.canvas.w as f64 * at.canvas.h as f64));
            }
            // A piece from anywhere, over what is there.
            let r = Rect { x: d.below(500) as i32 - 40, y: d.below(400) as i32 - 40, w: d.below(90) as i32, h: d.below(90) as i32 };
            copy(&mut buf, clip(r, whole));
            o.draw_part(&at, &mut buf, r);
            assert!(buf.copy_rect(whole) == all.copy_rect(whole), "round {round}: {r:?}");
        }
    }
    let mean = share.iter().sum::<f64>() / share.len() as f64;
    println!("{count} changes, at most {pieces} pieces; of a large canvas {:.0}% on average", mean * 100.0);
    assert!(count > 3000 && pieces <= 24);
}

// ------------------------------------------------------------------ how long, and to look at

/// All of the box drawn again, `DFV_SIZE` 1080 or 2160 high, and only what a move
/// by some pixels changes: `(the test program) overlay::tests::how_long --ignored
/// --nocapture`. (The canvas is the whole window: more than there will be.)
#[test]
#[ignore = "a measurement: bench it in fresh processes"]
fn how_long() {
    let high = std::env::var("DFV_SIZE").ok().and_then(|v| v.parse().ok()).unwrap_or(1080);
    let canvas = Rect { x: 0, y: 0, w: high * 16 / 9, h: high };
    let dpi = if high > 1500 { 192 } else { 96 };
    let mut buf = BackBuffer::new(canvas.w, canvas.h).unwrap();
    buf.fill(canvas, [90, 100, 110]);
    for (name, angle, size, lines) in [("level", 0.0, 0.8, false), ("turned", 13.0, 0.8, false), ("lines", 13.0, 0.8, true), ("small", 13.0, 0.1, true)] {
        let mut b = CropBox::new(6000, 4000, Some(1.5));
        b.set_angle(angle, None);
        b.place(3000.0, 2000.0, b.w * size);
        let mut o = Overlay { crop: Some(b), thirds: lines, safe: lines.then_some((0.9, 0.85)), ..Default::default() };
        let at = Place { canvas, view: View::fit(6000, 4000, canvas.w as f64, canvas.h as f64, dpi as f64 / 96.0), dpi };
        let mut times = [Vec::new(), Vec::new()];
        for k in 0..41 {
            let t0 = std::time::Instant::now();
            o.draw_part(&at, &mut buf, canvas);
            times[0].push(t0.elapsed().as_secs_f64() * 1e3);
            let t0 = std::time::Instant::now();
            let (_, parts) = o.change(&at, |o| o.key(&at, [Key::Left, Key::Right][k % 2], true));
            for r in parts {
                o.draw_part(&at, &mut buf, r);
            }
            times[1].push(t0.elapsed().as_secs_f64() * 1e3);
        }
        for (what, mut t) in ["all", "a move"].into_iter().zip(times) {
            t.sort_by(f64::total_cmp);
            println!("OVERLAY {high} {name}, {what}: median {:.3} worst {:.3} ms", t[20], t[40]);
        }
    }
}

/// The box over a picture as PNG files, to look at: `DFV_LOOK=folder`.
#[test]
#[ignore = "writes pictures to look at"]
fn to_look_at() {
    let Some(dir) = std::env::var_os("DFV_LOOK").map(PathBuf::from) else { return };
    for (name, angle, free, lines) in [("level", 0.0, false, false), ("turned_13", 13.0, false, false), ("freeform", 13.0, true, false), ("lines", 0.0, false, true), ("lines_turned_13", 13.0, false, true)] {
        for dpi in [96, 192] {
            let k = dpi as i32 / 96;
            let at = place(900 * k, 640 * k, View::fit(6000, 4000, 900.0 * k as f64, 640.0 * k as f64, k as f64), dpi);
            let mut b = CropBox::new(6000, 4000, if free { None } else { Some(1.5) });
            b.set_angle(angle, None);
            b.place(3100.0, 2100.0, b.w * 0.75);
            if free {
                b.h *= 0.8;
            }
            let o = Overlay { crop: Some(b), thirds: lines, safe: lines.then_some((0.93, 0.9)), ..Default::default() };
            let c = at.canvas;
            let mut buf = BackBuffer::new(c.x + c.w, c.y + c.h).unwrap();
            let stride = buf.stride();
            buf.fill(c, crate::viewer::render::CANVAS);
            for y in c.y..c.y + c.h {
                for x in c.x..c.x + c.w {
                    // A sky over hills.
                    let (u, v) = at.to_picture(x as f64 + 0.5, y as f64 + 0.5);
                    if (0.0..6000.0).contains(&u) && (0.0..4000.0).contains(&v) {
                        let hill = |far: f64, wide: f64, by: f64| v > far + 300.0 * ((u + by) / wide).sin() + 90.0 * ((u + by) / wide * 3.7).sin();
                        let p = match (hill(3100.0, 700.0, 0.0), hill(2500.0, 900.0, 2000.0)) {
                            (true, _) => [46.0, 82.0, 52.0],
                            (_, true) => [92.0, 124.0, 128.0],
                            _ => [120.0 + v / 25.0, 160.0 + v / 40.0, 215.0],
                        };
                        let i = y as usize * stride + x as usize * 4;
                        buf.pixels()[i..i + 3].copy_from_slice(&[p[2] as u8, p[1] as u8, p[0] as u8]);
                    }
                }
            }
            o.draw_part(&at, &mut buf, c);
            write_png(&dir.join(format!("overlay_{name}_{dpi}.png")), (c.w as usize, c.h as usize), &rgb(&buf, c));
        }
    }
}
