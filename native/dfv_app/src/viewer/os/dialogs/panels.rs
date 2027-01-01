//! The questions on macOS: AppKit's own panels and alerts, as sheets of the
//! viewer's window. A sheet begins and lets the program go on; its handler is called
//! by AppKit when it is over. (rfd begins one and then runs a loop of AppKit's until
//! it is over, from inside winit's: what winit has to tell waits in a queue then,
//! and the window isn't drawn.)

use std::path::Path;
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSModalResponse, NSModalResponseCancel, NSModalResponseOK, NSOpenPanel,
    NSPopUpButton, NSSavePanel, NSView, NSWindow,
};
use objc2_foundation::{NSArray, NSObject, NSString, NSURL};

use super::{short, End, Outcome, Owner, Tell};
use crate::viewer::os::{Answer, Ask, Buttons, Filter};

/// The window the view is in. None: no view, or not the main thread.
fn window(owner: Owner) -> Option<(Retained<NSWindow>, MainThreadMarker)> {
    let Owner::AppKit(view) = owner else { return None };
    let view = NonNull::new(view.cast::<NSView>())?;
    let main = MainThreadMarker::new()?;
    // SAFETY: the view of a window that is open, on the main thread.
    unsafe { view.as_ref() }.window().map(|w| (w, main))
}

/// A box with words. `Err`: there is no window to put it on.
pub fn message(owner: Owner, title: &str, text: &str, buttons: Buttons, to: Tell) -> Result<End, Tell> {
    let Some((window, main)) = window(owner) else { return Err(to) };
    let alert = alert(title, text, buttons, main);
    let two = buttons == Buttons::YesNo;
    let over = RcBlock::new(move |button: NSModalResponse| {
        to.say(Outcome::Said(match button {
            _ if !two => Answer::Cancelled,
            b if b == NSAlertFirstButtonReturn => Answer::Yes,
            b if b == NSAlertSecondButtonReturn => Answer::No,
            _ => Answer::Cancelled,
        }));
    });
    alert.beginSheetModalForWindow_completionHandler(&window, Some(&over));
    Ok(Box::new(move || window.endSheet_returnCode(&alert.window(), NSModalResponseCancel)))
}

/// Its first line is the heavy one, as a Mac's alerts have it. (They show no title.)
fn alert(title: &str, text: &str, buttons: Buttons, main: MainThreadMarker) -> Retained<NSAlert> {
    let alert = NSAlert::new(main);
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    alert.setMessageText(&NSString::from_str(if first.is_empty() { title } else { first }));
    alert.setInformativeText(&NSString::from_str(rest));
    if buttons == Buttons::YesNo {
        alert.addButtonWithTitle(&NSString::from_str("Yes"));
        // (Esc is "Cancel"'s by itself, and no other button's.)
        alert.addButtonWithTitle(&NSString::from_str("No")).setKeyEquivalent(&NSString::from_str("\u{1b}"));
    } else {
        alert.addButtonWithTitle(&NSString::from_str("OK"));
    }
    alert
}

/// The dialog for a file. `Err`: there is no window to put it on.
pub fn file(owner: Owner, question: &Ask, to: Tell) -> Result<End, Tell> {
    let Some((window, main)) = window(owner) else { return Err(to) };
    let Some((panel, picks)) = panel(question, main) else { return Err(to) };
    let its = panel.clone();
    let over = RcBlock::new(move |button: NSModalResponse| {
        // (A sheet may be there still, and what comes next would wait behind it.)
        its.orderOut(None);
        let path = if button == NSModalResponseOK { its.URL().and_then(|u| u.to_file_path()) } else { None };
        to.say(Outcome::Said(path.map_or(Answer::Cancelled, |path| Answer::File { path, filter: picks.picked() })));
    });
    panel.beginSheetModalForWindow_completionHandler(&window, &over);
    // SAFETY: a panel of ours; who asks doesn't matter to it.
    Ok(Box::new(move || unsafe { panel.cancel(None) }))
}

/// The panel with everything it is to show, not shown. None: a question for a box, or
/// the system gives no panel. (It is a program of the system's own: where that doesn't
/// answer, AppKit waits for a minute and then has none, which its Rust names don't know.)
pub fn panel(question: &Ask, main: MainThreadMarker) -> Option<(Retained<NSSavePanel>, Retained<Picks>)> {
    let of_folder = matches!(question, Ask::Folder { .. });
    let (panel, title, folder, filters, chosen) = match question {
        Ask::Open { title, folder, .. } | Ask::Folder { title, folder } => {
            // SAFETY: a class method without arguments, on the main thread; it gives a panel or none.
            let open: Option<Retained<NSOpenPanel>> = unsafe { msg_send![NSOpenPanel::class(), openPanel] };
            let open = open?;
            open.setCanChooseFiles(!of_folder);
            open.setCanChooseDirectories(of_folder);
            open.setCanCreateDirectories(of_folder);
            open.setAllowsMultipleSelection(false);
            // (The list of kinds is under "Show Options" else.)
            open.setAccessoryViewDisclosed(!of_folder);
            let filters: &[Filter] = if let Ask::Open { filters, .. } = question { filters } else { &[] };
            (open.into_super(), title, Some(&**folder), filters, 0)
        }
        Ask::Save { title, start, filters, chosen } => {
            // SAFETY: as above.
            let save: Option<Retained<NSSavePanel>> = unsafe { msg_send![NSSavePanel::class(), savePanel] };
            let save = save?;
            if let Some(name) = start.file_name() {
                save.setNameFieldStringValue(&NSString::from_str(&name.to_string_lossy()));
            }
            save.setCanCreateDirectories(true);
            // An ending of another kind may be typed; whoever asked goes by that.
            save.setAllowsOtherFileTypes(true);
            save.setExtensionHidden(false);
            (save, title, start.parent(), &filters[..], *chosen)
        }
        Ask::Message { .. } => return None,
    };
    // (A sheet has no title bar: its words go above the files.)
    panel.setTitle(Some(&NSString::from_str(title)));
    panel.setMessage(Some(&NSString::from_str(title)));
    if let Some(at) = folder.filter(|f| f.is_dir()).and_then(|f: &Path| NSURL::from_directory_path(f)) {
        panel.setDirectoryURL(Some(&at));
    }
    let picks = Picks::new(&panel, filters, chosen, main);
    Some((panel, picks))
}

pub struct Of {
    panel: Retained<NSSavePanel>,
    list: Retained<NSPopUpButton>,
    /// The endings of each filter; None: every file.
    endings: Vec<Option<Vec<String>>>,
}

define_class!(
    // SAFETY: NSObject asks nothing of who is made from it, and there is no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "DFVPicks"]
    #[ivars = Of]
    /// The list of kinds in a file panel, which AppKit has only since macOS 15, and
    /// without telling which was picked: it hears of another one and tells the panel.
    pub struct Picks;

    impl Picks {
        #[unsafe(method(picked:))]
        fn heard(&self, _sender: Option<&AnyObject>) {
            self.follow();
        }
    }
);

impl Picks {
    fn new(panel: &Retained<NSSavePanel>, filters: &[Filter], chosen: usize, main: MainThreadMarker) -> Retained<Picks> {
        let list = NSPopUpButton::new(main);
        for f in filters {
            list.addItemWithTitle(&NSString::from_str(&short(&f.label)));
        }
        let endings = filters.iter().map(|f| {
            let all: Option<Vec<String>> = f.patterns.iter().map(|p| p.strip_prefix("*.").filter(|e| *e != "*").map(String::from)).collect();
            all.filter(|e| !e.is_empty())
        });
        let of = Of { panel: panel.clone(), list: list.clone(), endings: endings.collect() };
        // SAFETY: NSObject's own `init`.
        let picks: Retained<Picks> = unsafe { msg_send![super(Picks::alloc(main).set_ivars(of)), init] };
        if filters.len() > 1 {
            list.selectItemAtIndex(chosen.min(filters.len() - 1) as isize);
            // SAFETY: it has that method, and lives as long as the panel's handler does.
            unsafe {
                list.setTarget(Some(&picks));
                list.setAction(Some(sel!(picked:)));
            }
            list.sizeToFit();
            panel.setAccessoryView(Some(&list));
        }
        picks.follow();
        picks
    }

    pub fn picked(&self) -> usize {
        usize::try_from(self.ivars().list.indexOfSelectedItem()).unwrap_or(0)
    }

    /// The panel shows (or saves as) the kinds of the filter picked.
    fn follow(&self) {
        let of = self.ivars();
        let endings = of.endings.get(self.picked()).and_then(|e| e.as_ref());
        let types = endings.map(|all| NSArray::from_retained_slice(&all.iter().map(|e| NSString::from_str(e)).collect::<Vec<_>>()));
        // (`allowedContentTypes` would take the types a Mac knows; most of a camera's
        // and all of ours that it doesn't know would need one made up for them.)
        #[allow(deprecated)]
        of.panel.setAllowedFileTypes(types.as_deref());
        of.panel.validateVisibleColumns();
    }
}

#[cfg(test)]
mod tests;
