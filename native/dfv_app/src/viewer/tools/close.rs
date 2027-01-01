//! The question when the window is closed while a file is being saved
//! (`ask_close_during_save`, deep_field_viewer.py 2797-2824).

use dfv_engine::export::formats::SaveFormat;

use super::dialog::Dialog;
use super::words;
use crate::viewer::ui::host::Host;
use crate::viewer::ui::{Change, Control, Id, Node, Tree};
use crate::viewer::words::APP_NAME;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Close when the file is saved.
    Finish,
    /// Give the save up, then close.
    Stop,
    KeepOpen,
}

const TEXT: Id = 0;
const MORE: Id = 1;
const ROOM: Id = 2;
pub const FINISH: Id = 3;
pub const STOP: Id = 4;
pub const KEEP: Id = 5;

/// The box. `name`: the file that is being saved.
pub fn dialog(name: &str, format: &SaveFormat, host: impl FnOnce(Tree) -> Host) -> Dialog {
    ask(&words::still_saving(name), &words::still_saving_more(format), host)
}

/// The box with other words: `batch` asks the same. Enter and Esc keep the window
/// open, as there.
pub fn ask(text: &str, more: &str, host: impl FnOnce(Tree) -> Host) -> Dialog {
    let beside = |n: Node| Node { beside: true, ..n };
    let grow = |n: Node| Node { grow: true, ..n };
    let tree = Tree {
        nodes: vec![
            Node::new(TEXT, Control::Label, text),
            grow(Node::new(MORE, Control::Label, more)),
            grow(Node::new(ROOM, Control::Label, "")),
            beside(Node::new(FINISH, Control::Button, words::FINISH_THEN_CLOSE)),
            beside(Node::new(STOP, Control::Button, words::STOP_AND_CLOSE)),
            beside(Node::new(KEEP, Control::Button, words::KEEP_OPEN)),
        ],
        ..Tree::default()
    };
    let nothing: fn(&mut Tree, Change) = |_, _| ();
    Dialog::new(APP_NAME.into(), host(tree), KEEP, KEEP, KEEP, nothing)
}

/// The file has been saved while it is asked: it says so, and either button that
/// closes the window does it at once.
pub fn saved(asked: &mut Dialog, name: &str) {
    say(asked, &words::saved_meanwhile(name));
}

pub fn say(asked: &mut Dialog, text: &str) {
    asked.say(TEXT, text);
    asked.say(MORE, words::NOTHING_IN_THE_WAY);
}

/// What the button that ended it means. (None: it could not be asked.)
pub fn choice(button: Option<Id>) -> Choice {
    match button {
        Some(FINISH) => Choice::Finish,
        Some(STOP) => Choice::Stop,
        _ => Choice::KeepOpen,
    }
}
