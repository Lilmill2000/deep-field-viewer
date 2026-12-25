//! What a screen reader finds while the tool is open, in the panel, the preview's
//! window and the options, and that what it asks for goes the way of the mouse and
//! the keys.

use super::super::panel::id;
use super::super::options;
use super::tests::{Rig, CTRL, NONE};
use super::*;
use crate::viewer::app_events::{asked, parts};
use crate::viewer::os::{Answer, Event, Win};
use crate::viewer::ui::access::tests::{check, covers, lines};
use crate::viewer::ui::access::{Key as Node, Kind, Typed, PANEL};

/// The window's parts: all of the panel's, each in its place in the panel.
fn now(rig: &Rig, what: &str) -> Parts {
    let p = parts().unwrap();
    check(&p, what);
    let of = of(rig);
    rig.panel(|panel| covers(&p, of, &panel.host.tree, what));
    let panel = p.list.iter().find(|p| p.key == PANEL).expect("the panel").place;
    for n in p.list.iter().filter(|p| p.key.of == of && p.kind != Kind::Item) {
        assert!(n.place.x >= panel.x && n.place.x + n.place.w <= panel.x + panel.w, "{what}: {n:?}");
        assert!(n.inside.is_some_and(|k| k == PANEL || k.of == of), "{n:?}");
    }
    p
}

/// The tool's number.
fn of(rig: &Rig) -> u32 {
    rig.v.app(|a| a.tools.open.iter().find(|o| o.tool.stands().is_some()).unwrap().id)
}

/// A reader asks this of control `id` of the panel.
fn ask(rig: &Rig, id: Id, what: Asked) {
    asked(rig.win(), Node { of: of(rig), id, item: 0 }, what);
    rig.quiet();
}

fn text(s: &str) -> Asked {
    Asked::Text(Typed::new(s))
}

fn of_other(win: Win, what: &str) -> Parts {
    let p = win.parts().expect("not busy");
    check(&p, what);
    p
}

#[test]
fn the_panel_in_every_mode_and_format() {
    let rig = Rig::new("reads", (1300, 1000), 96);
    for mode in [id::RESOLUTION, id::PRINT, id::FREEFORM] {
        ask(&rig, mode, Asked::Press);
        assert!(rig.panel(|p| p.host.tree.node(mode).unwrap().control == Control::Radio { on: true }));
        let p = now(&rig, &format!("mode {mode}"));
        println!("{}\n", lines(&p).join("\n"));
    }
    for (k, f) in offered().iter().enumerate() {
        ask(&rig, id::FORMAT, Asked::Choose(k));
        assert_eq!(rig.panel(|p| p.model.format.key), f.key);
        now(&rig, f.key);
    }
    // Its open list.
    ask(&rig, id::FORMAT, Asked::Open(true));
    let p = now(&rig, "the list");
    let items: Vec<_> = p.list.iter().filter(|p| p.kind == Kind::Item).collect();
    assert_eq!(items.len(), offered().len());
    asked(rig.win(), items[1].key, Asked::Press);
    rig.quiet();
    assert_eq!(rig.panel(|p| (p.model.format.key, p.popup())), (offered()[1].key, false));
    rig.agrees();
    rig.end();
}

/// The same by a reader and by the mouse and the keys.
#[test]
fn it_does_what_the_mouse_and_the_keys_do() {
    let a = Rig::new("reads-a", (1300, 1000), 96);
    let state = |r: &Rig| (r.crop(), r.panel(|p| (p.model.print.clone(), p.model.format.key, p.model.quality(p.model.format), p.model.thirds)));
    a.click(id::PRINT);
    a.put(id::WIDTH, "12");
    a.put(id::HEIGHT, "9");
    a.put(id::ANGLE, "3.5");
    a.click(id::THIRDS);
    a.format("jpeg");
    a.put(id::QUALITY, "61");
    let by_hand = state(&a);
    a.end();
    let r = Rig::new("reads-b", (1300, 1000), 96);
    ask(&r, id::PRINT, Asked::Press);
    ask(&r, id::WIDTH, text("12"));
    ask(&r, id::HEIGHT, text("9"));
    ask(&r, id::ANGLE, Asked::Number(3.5));
    ask(&r, id::THIRDS, Asked::Press);
    ask(&r, id::FORMAT, Asked::Choose(offered().iter().position(|f| f.key == "jpeg").unwrap()));
    ask(&r, id::QUALITY, Asked::Number(61.0));
    assert_eq!(state(&r), by_hand);
    r.agrees();
    assert!(r.keys(), "it has the keyboard, as after a click");
    now(&r, "after all that");

    // Export: the file is asked for as ever, and what comes of it is read out.
    r.answer(Answer::File { path: r.dir.join("x.jpg"), filter: 0 });
    ask(&r, id::EXPORT_NOW, Asked::Press);
    r.wait();
    assert!(r.dir.join("x.jpg").is_file());
    let p = now(&r, "saved");
    assert!(p.list.iter().any(|p| p.kind == Kind::News && p.name.contains("x.jpg")), "{:#?}", lines(&p));
    r.end();
}

/// The preview's window and the box with a format's options.
#[test]
fn the_other_windows() {
    let rig = Rig::new("reads-others", (1300, 1000), 96);
    ask(&rig, id::PREVIEW, Asked::Press);
    rig.until("the preview", |t| !t.previewer.state().busy);
    let [window] = rig.others()[..] else { panic!("no window") };
    let p = of_other(window, "the preview");
    println!("{}\n", lines(&p).join("\n"));
    let tree = rig.tool(|t| t.previewer.strip_tree());
    covers(&p, 1, &tree, "the preview's strip");
    assert!(p.list.iter().any(|p| p.kind == Kind::Picture) && !p.asks);
    assert!(p.list.iter().filter(|p| p.kind == Kind::Picture).all(|p| p.place.w > 100 && !p.name.is_empty()));
    let quality = p.list.iter().find(|p| p.kind == Kind::Number).unwrap().key;
    window.hear(Event::Asked { id: quality.id, what: Asked::Number(40.0) });
    rig.quiet();
    assert_eq!(rig.panel(|p| p.model.quality(p.model.format).0), 40);
    assert_eq!(of_other(window, "the preview").list.iter().find(|p| p.key == quality).unwrap().value, "40");
    window.hear(Event::Key { key: Key::Escape, mods: NONE, repeat: false });
    rig.quiet();

    // Save as: the options.
    rig.answer(Answer::File { path: rig.dir.join("y.jpg"), filter: 0 });
    assert!(rig.key(Key::Char('s'), CTRL));
    let [window] = rig.others()[..] else { panic!("no box") };
    let p = of_other(window, "the options");
    println!("{}\n", lines(&p).join("\n"));
    assert!(p.asks && p.focus.is_some());
    window.hear(Event::Asked { id: options::id::SAVE, what: Asked::Press });
    rig.quiet();
    rig.wait();
    assert!(rig.dir.join("y.jpg").is_file() && rig.others().is_empty());
    rig.end();
}
