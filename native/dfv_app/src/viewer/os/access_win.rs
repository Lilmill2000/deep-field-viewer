//! A window's parts (`ui::access`) for Windows' screen readers, through AccessKit's
//! adapter for UI Automation.
//!
//! Nothing of this is there before a reader asks (`WM_GETOBJECT`): no adapter, no
//! list of parts, and UIAutomationCore.dll isn't in the process (`late`). From then
//! on the window tells the reader what is new after each paint (`tell`): all that
//! can be seen of a change is painted, and it is told once however many changes there
//! were. What the reader wants done may come on any thread, waits in `WANTED`, and is
//! taken by the window's own (`wanted`).
//!
//! The windows are numbers here: AccessKit has a `windows` crate of another version,
//! with an `HWND` of its own.

use std::cell::RefCell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Mutex;

use accesskit::{
    Action, ActionData, ActionHandler, ActionRequest, ActivationHandler, Live, Node, NodeId, Rect, Role, Toggled, TreeId,
    TreeInfo, TreeUpdate,
};
use accesskit_windows::{Adapter, QueuedEvents, HWND, LPARAM, LRESULT, WPARAM};

use super::wants::reader_runs;
use super::win::Win;
use crate::viewer::ui::access::{Asked, Key, Kind, Part, Parts, Typed};

mod late;

/// What a reader asks a window for (UiaRootObjectId, OBJID_CLIENT).
const ROOT_OBJECT: i32 = -25;
const CLIENT_OBJECT: i32 = -4;

/// The window itself, among its parts.
const WINDOW: NodeId = NodeId(0);

/// A window that a reader has asked.
struct Teller {
    window: isize,
    adapter: Adapter,
    /// What the reader knows.
    told: Option<Parts>,
}

thread_local! {
    static TELLERS: RefCell<Vec<Teller>> = const { RefCell::new(Vec::new()) };
}

/// Do `f` with `window`'s teller, if a reader has asked. (Never with a call into UI
/// Automation in it: that may ask the window again before it is back.)
fn with<R>(window: isize, f: impl FnOnce(&mut Teller) -> R) -> Option<R> {
    TELLERS.with_borrow_mut(|all| all.iter_mut().find(|t| t.window == window).map(f))
}

/// `WM_GETOBJECT`: the answer, or None: it is for Windows to answer. `front`: the
/// window has the keyboard.
pub fn get_object(window: isize, wp: usize, lp: isize, front: bool, parts: impl Fn() -> Option<Parts>) -> Option<isize> {
    // (The upper half may be anything.)
    let object = lp as i32;
    let known = with(window, |_| ()).is_some();
    // Many a program that is no reader asks every new window for its `CLIENT_OBJECT`:
    // that alone doesn't bring UI Automation in.
    if object != ROOT_OBJECT && (object != CLIENT_OBJECT || !known && !reader_runs()) {
        return None;
    }
    if !known {
        // UI Automation is loaded here, and may ask this window again on the way:
        // that is answered in full, from a teller of its own if there is none yet.
        let adapter = late::there().then(|| Adapter::new(HWND(window as *mut _), front, Hears(window)))?;
        if with(window, |_| ()).is_none() {
            TELLERS.with_borrow_mut(|all| all.push(Teller { window, adapter, told: None }));
        }
    }
    let new = with(window, |t| t.told.is_none())?.then(parts).flatten();
    let mut first = First { parts: new.as_ref(), given: false };
    let answer = with(window, |t| t.adapter.handle_wm_getobject(WPARAM(wp), LPARAM(lp), &mut first))??;
    let answer: LRESULT = answer.into();
    let given = first.given;
    let told = with(window, |t| {
        t.told = t.told.take().or(new.filter(|_| given));
        t.told.is_some()
    });
    if told == Some(false) {
        // (Nothing may ever change in the window: it is told when it is free again.)
        Win(window).post_asked();
    }
    Some(answer.0)
}

/// The list for a reader that asks for the first time. (None: the viewer is busy. The
/// adapter asks only once; the next `tell` has it then.)
struct First<'a> {
    parts: Option<&'a Parts>,
    /// The adapter has asked, and got it.
    given: bool,
}

impl ActivationHandler for First<'_> {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        self.given = self.parts.is_some();
        self.parts.map(update)
    }
}

/// The window may show something else now: a reader that has asked hears what.
/// Without one this is a look at an empty list.
pub fn tell(window: isize, parts: impl FnOnce() -> Option<Parts>) {
    if with(window, |_| ()).is_none() {
        return;
    }
    let Some(now) = parts() else { return };
    raise(with(window, |t| {
        if t.told.as_ref() == Some(&now) {
            return None;
        }
        let news = t.adapter.update_if_active(|| update(&now));
        t.told = Some(now);
        news
    }));
}

/// The window has the keyboard now, or has lost it.
pub fn front(window: isize, front: bool) {
    raise(with(window, |t| t.adapter.update_window_focus_state(front)));
}

fn raise(news: Option<Option<QueuedEvents>>) {
    if let Some(Some(news)) = news {
        // (It stops at an event that UI Automation refuses, of which nobody hears then.)
        let _ = catch_unwind(AssertUnwindSafe(|| news.raise()));
    }
}

/// The window is going.
pub fn gone(window: isize) {
    let gone = TELLERS.with_borrow_mut(|all| all.iter().position(|t| t.window == window).map(|i| all.swap_remove(i)));
    drop(gone);
    if let Ok(mut all) = WANTED.lock() {
        all.retain(|w| w.0 != window);
    }
}

// ------------------------------------------------------------------ what is wanted

/// What readers want done, in that order: in which window, with what, what.
static WANTED: Mutex<Vec<(isize, Key, Asked)>> = Mutex::new(Vec::new());

/// What waits for `window` (`ASKED`).
pub fn wanted(window: isize) -> Vec<(Key, Asked)> {
    let Ok(mut all) = WANTED.lock() else { return Vec::new() };
    let (mine, others) = std::mem::take(&mut *all).into_iter().partition(|w| w.0 == window);
    *all = others;
    let mine: Vec<(isize, Key, Asked)> = mine;
    mine.into_iter().map(|(_, key, what)| (key, what)).collect()
}

struct Hears(isize);

impl ActionHandler for Hears {
    fn do_action(&mut self, asked: ActionRequest) {
        let what = match (asked.action, asked.data) {
            (Action::Click, _) => Asked::Press,
            (Action::Focus, _) => Asked::Focus,
            (Action::Expand, _) => Asked::Open(true),
            (Action::Collapse, _) => Asked::Open(false),
            (Action::ScrollIntoView, _) => Asked::Show,
            (Action::SetValue, Some(ActionData::Value(words))) => Asked::Text(Typed::new(&words)),
            (Action::SetValue, Some(ActionData::NumericValue(v))) => Asked::Number(v),
            _ => return,
        };
        let Some(key) = Key::of_number(asked.target_node.0) else { return };
        if let Ok(mut all) = WANTED.lock() {
            all.push((self.0, key, what));
        }
        Win(self.0).post_asked();
    }
}

// ------------------------------------------------------------------ as AccessKit has it

fn update(parts: &Parts) -> TreeUpdate {
    let id = |key: Key| NodeId(key.number());
    // An open list lies over what is below it: it, and what it is in, come last then
    // (AccessKit looks from the end for what is under the pointer).
    let part = |key: Key| parts.list.iter().find(|p| p.key == key);
    let open = parts.list.iter().find(|p| p.open == Some(true)).map(|p| p.key);
    let over: Vec<Key> = std::iter::successors(open, |&k| part(k)?.inside).collect();
    let inside = |of: Option<Key>| {
        let mut all: Vec<Key> = parts.list.iter().filter(|p| p.inside == of).map(|p| p.key).collect();
        all.sort_by_key(|k| over.contains(k));
        all.into_iter().map(id).collect::<Vec<_>>()
    };
    // (Its name is the window's title.)
    let mut window = Node::new(if parts.asks { Role::Dialog } else { Role::Window });
    window.set_children(inside(None));
    let mut nodes = vec![(WINDOW, window)];
    for p in &parts.list {
        let mut n = node(p);
        n.set_children(inside(Some(p.key)));
        nodes.push((id(p.key), n));
    }
    let there = |key: &Key| part(*key).is_some();
    TreeUpdate { nodes, tree: Some(TreeInfo::new(WINDOW)), tree_id: TreeId::ROOT, focus: parts.focus.filter(there).map_or(WINDOW, id) }
}

fn node(p: &Part) -> Node {
    let mut n = Node::new(match p.kind {
        Kind::Bar => Role::Toolbar,
        Kind::Status => Role::Status,
        Kind::Panel => Role::Pane,
        Kind::Group => Role::Group,
        Kind::Words | Kind::News => Role::Label,
        Kind::Picture => Role::Image,
        Kind::Button => Role::Button,
        Kind::Tick => Role::CheckBox,
        Kind::Radio => Role::RadioButton,
        Kind::List => Role::ComboBox,
        Kind::TypedList => Role::EditableComboBox,
        Kind::Item => Role::ListBoxOption,
        Kind::Field => Role::TextInput,
        Kind::Number => Role::SpinButton,
        Kind::Slider => Role::Slider,
        Kind::Progress => Role::ProgressIndicator,
    });
    match p.kind {
        // (What a label says is its value.)
        Kind::Words | Kind::News => n.set_value(p.name.as_str()),
        _ => n.set_label(p.name.as_str()),
    }
    match p.kind {
        Kind::News => n.set_live(Live::Polite),
        // (Not `set_clips_children` for the panel: AccessKit would leave out what is
        // scrolled away.)
        Kind::Item => n.set_selected(p.on == Some(true)),
        Kind::List | Kind::TypedList | Kind::Field | Kind::Number | Kind::Slider | Kind::Progress => n.set_value(p.value.as_str()),
        _ => {
            if let Some(on) = p.on {
                n.set_toggled(if on { Toggled::True } else { Toggled::False });
            }
        }
    }
    if let Some([value, least, most, step]) = p.number {
        n.set_numeric_value(value);
        n.set_min_numeric_value(least);
        n.set_max_numeric_value(most);
        n.set_numeric_value_step(step);
    }
    // (UI Automation has a place for the keys, but AccessKit doesn't fill it.)
    let more = match (&p.help[..], &p.keys[..]) {
        (help, "") => help.into(),
        ("", keys) => keys.into(),
        (help, keys) => format!("{help} ({keys})"),
    };
    if !more.is_empty() {
        n.set_description(more);
    }
    if let Some(open) = p.open {
        n.set_expanded(open);
    }
    if !p.enabled {
        n.set_disabled();
    }
    let r = p.place;
    n.set_bounds(Rect { x0: r.x as f64, y0: r.y as f64, x1: (r.x + r.w) as f64, y1: (r.y + r.h) as f64 });
    if p.enabled {
        let does: &[Action] = match p.kind {
            Kind::Button | Kind::Tick | Kind::Radio | Kind::Item => &[Action::Click],
            Kind::List | Kind::TypedList => &[Action::Expand, Action::Collapse, Action::SetValue],
            Kind::Field | Kind::Number | Kind::Slider => &[Action::SetValue],
            _ => &[],
        };
        does.iter().for_each(|a| n.add_action(*a));
    }
    if p.keyboard {
        n.add_action(Action::Focus);
    }
    if p.key.of != 0 {
        n.add_action(Action::ScrollIntoView);
    }
    n
}

#[cfg(test)]
mod tests;
