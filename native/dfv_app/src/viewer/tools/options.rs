//! The options of "Save as": the quality, and lossless where the format has it
//! (1.1.0's `SaveOptions`, deep_field_viewer.py 1252-1291). Asked for a format
//! that has a quality, before the whole picture is saved in it.

use dfv_engine::export::formats::SaveFormat;

use super::dialog::Dialog;
use super::words;
use crate::viewer::ui::edit::shown;
use crate::viewer::ui::host::Host;
use crate::viewer::ui::style::Role;
use crate::viewer::ui::{Change, Control, Id, Node, Tree};

pub mod id {
    use super::Id;

    pub const SUMMARY: Id = 0;
    pub const WORD: Id = 1;
    pub const SLIDER: Id = 2;
    pub const NUMBER: Id = 3;
    pub const LOSSLESS: Id = 4;
    pub const NOTE: Id = 5;
    pub const ROOM: Id = 6;
    pub const SAVE: Id = 7;
    pub const CANCEL: Id = 8;
}

/// The box: `summary` says what is saved, `quality` and `lossless` are what is
/// offered.
pub fn dialog(format: &SaveFormat, summary: &str, (quality, lossless): (u8, bool), host: impl FnOnce(Tree) -> Host) -> Dialog {
    let quality = quality.clamp(1, 100);
    let number = Control::Number {
        value: quality.into(),
        text: shown(quality.into(), 0),
        min: 1.0,
        max: 100.0,
        step: 1.0,
        decimals: 0,
        suffix: "",
        wraps: false,
        live: true,
    };
    let beside = |n: Node| Node { beside: true, ..n };
    let grow = |n: Node| Node { grow: true, ..n };
    let named = |n: Node| Node { words: words::QUALITY.into(), ..n };
    let mut tree = Tree {
        nodes: vec![
            Node::new(id::SUMMARY, Control::Label, summary),
            Node::new(id::WORD, Control::Label, words::QUALITY),
            named(grow(beside(Node::new(id::SLIDER, Control::Slider { value: quality.into(), min: 1, max: 100 }, "")))),
            named(beside(Node::new(id::NUMBER, number, ""))),
            Node { shown: format.lossless, ..Node::new(id::LOSSLESS, Control::Tick { on: false }, words::LOSSLESS_EXACT) },
            Node { role: Role::Dim, shown: !format.note.is_empty(), ..grow(Node::new(id::NOTE, Control::Label, format.note)) },
            grow(Node::new(id::ROOM, Control::Label, "")),
            beside(Node::new(id::SAVE, Control::Button, words::SAVE)),
            beside(Node::new(id::CANCEL, Control::Button, words::CANCEL)),
        ],
        ..Tree::default()
    };
    let lossless = lossless && format.lossless;
    if lossless {
        tree.nodes[id::LOSSLESS as usize].control = Control::Tick { on: true };
        follow(&mut tree, Change::Ticked(id::LOSSLESS, true));
    }
    let first = if lossless { id::LOSSLESS } else { id::SLIDER };
    Dialog::new(words::options_title(format), host(tree), id::SAVE, id::CANCEL, first, follow)
}

/// The slider and the number say the same, and are off while it is lossless.
fn follow(tree: &mut Tree, change: Change) {
    match change {
        Change::Slid(id::SLIDER, to) => {
            if let Some(Control::Number { value, text, .. }) = tree.node_mut(id::NUMBER).map(|n| &mut n.control) {
                (*value, *text) = (to.into(), shown(to.into(), 0));
            }
        }
        Change::Number(id::NUMBER, to) => {
            if let Some(Control::Slider { value, .. }) = tree.node_mut(id::SLIDER).map(|n| &mut n.control) {
                *value = to as i32;
            }
        }
        Change::Ticked(id::LOSSLESS, on) => {
            for id in [id::SLIDER, id::NUMBER] {
                if let Some(n) = tree.node_mut(id) {
                    n.enabled = !on;
                }
            }
        }
        _ => {}
    }
}

/// The quality and lossless as the box says them now.
pub fn chosen(tree: &Tree) -> (u8, bool) {
    let control = |id: Id| tree.node(id).map(|n| &n.control);
    let quality = match control(id::NUMBER) {
        Some(Control::Number { value, .. }) => value.clamp(1.0, 100.0) as u8,
        _ => 90,
    };
    (quality, control(id::LOSSLESS) == Some(&Control::Tick { on: true }))
}
