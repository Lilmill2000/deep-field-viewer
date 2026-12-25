//! The desktop's own file dialogs, through its portal: `org.freedesktop.portal
//! .FileChooser` (its version 3 or later says which filter was picked). The call
//! names a request; what the user chose comes as that request's `Response`, a
//! second or an hour later.

use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use super::bus::{self, Addresses, Bus, Head, In, Message, Out, Why, SIGNAL};
use super::short;
use crate::viewer::os::{Answer, Ask, Filter};

pub const PORTAL: &str = "org.freedesktop.portal.Desktop";
pub const OBJECT: &str = "/org/freedesktop/portal/desktop";
const CHOOSER: &str = "org.freedesktop.portal.FileChooser";
const REQUEST: &str = "org.freedesktop.portal.Request";

/// How long the viewer waits for a program. (For the user it waits for ever.)
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub bus: Duration,
    /// Until the portal says that it will ask. The bus may have to start it.
    pub portal: Duration,
    /// Nobody closes a dialog as soon as this after the portal's answer, before
    /// which there is none: it couldn't be shown.
    pub soon: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { bus: Duration::from_secs(5), portal: Duration::from_secs(25), soon: Duration::from_millis(300) }
    }
}

/// Ask for a file (`Ask::Open`, `Ask::Save`) over the window `parent` names and
/// wait: the file and its filter's number, `Cancelled`: the user wants none, or
/// `Ended`: there is none, and the portal doesn't say why. When `stop` ends the
/// dialog is taken away.
pub fn choose(at: &Addresses, question: &Ask, parent: &str, stop: UnixStream, limits: Limits) -> Result<Answer, Why> {
    static ASKED: AtomicU32 = AtomicU32::new(0);
    let (member, title, filters, picked) = match question {
        Ask::Open { title, filters, .. } => ("OpenFile", title, filters, 0),
        Ask::Folder { title, .. } => ("OpenFile", title, &Vec::new(), 0),
        Ask::Save { title, filters, chosen, .. } => ("SaveFile", title, filters, *chosen),
        Ask::Message { .. } => return Ok(Answer::Cancelled),
    };
    let mut bus = Bus::session(at, Some(stop), limits.bus)?;
    // Before the call, or the answer could come before anybody listens.
    bus.listen(&format!("type='signal',interface='{REQUEST}',member='Response'"))?;
    bus.listen(&format!("type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{PORTAL}'"))?;

    let token = format!("dfv{}_{}", std::process::id(), ASKED.fetch_add(1, Ordering::Relaxed));
    let mut body = Out::default();
    body.str(parent);
    body.str(&plain(title));
    body.array(8, |o| {
        o.entry("handle_token", "s", |o| o.str(&token));
        o.entry("modal", "b", |o| o.u32(1));
        match question {
            Ask::Open { folder, .. } => in_folder(o, folder),
            Ask::Folder { folder, .. } => {
                in_folder(o, folder);
                o.entry("directory", "b", |o| o.u32(1));
            }
            Ask::Save { start, .. } => {
                start.parent().iter().for_each(|f| in_folder(o, f));
                if let Some(name) = start.file_name() {
                    o.entry("current_name", "s", |o| o.str(&name.to_string_lossy()));
                }
            }
            Ask::Message { .. } => {}
        }
        if !filters.is_empty() {
            o.entry("filters", "a(sa(us))", |o| o.array(8, |o| filters.iter().for_each(|f| put(o, f))));
        }
        if let Some(f) = filters.get(picked) {
            o.entry("current_filter", "(sa(us))", |o| put(o, f));
        }
    });
    let head = Head { to: PORTAL, path: OBJECT, interface: CHOOSER, member, signature: "ssa{sv}", ..Default::default() };
    let reply = match bus.call(&head, &body.0, None, limits.portal) {
        // (The request has the name it was to have.)
        Err(why @ (Why::GivenUp | Why::Silent)) => {
            let me = bus.name.trim_start_matches(':').replace('.', "_");
            end(&mut bus, PORTAL, &format!("{OBJECT}/request/{me}/{token}"));
            return Err(why);
        }
        other => other?,
    };
    // (Only now: until here the bus may have been starting it.)
    let begun = Instant::now();
    let request = Some(&*reply.signature).filter(|s| *s == "o").and_then(|_| reply.body().str()).ok_or(Why::Rubbish)?;
    loop {
        let m = match bus.next(None) {
            Err(Why::GivenUp) => {
                end(&mut bus, &reply.sender, request);
                return Err(Why::GivenUp);
            }
            other => other?,
        };
        if m.kind != SIGNAL {
            continue;
        }
        if m.member == "Response" && m.path == request && m.sender == reply.sender {
            return match response(&m, filters).ok_or(Why::Rubbish)? {
                (0, path, filter) => Ok(Answer::File { path: path.ok_or(Why::Rubbish)?, filter: filter.unwrap_or(picked) }),
                (1, ..) => Ok(Answer::Cancelled),
                // The program that shows the dialog for the portal can't be started, or
                // has ended. Older ones say 2 for a dialog closed by its window's button, too.
                _ if begun.elapsed() < limits.soon => Err(Why::Nobody),
                _ => Ok(Answer::Ended),
            };
        }
        if m.member == "NameOwnerChanged" && m.sender == "org.freedesktop.DBus" && gone(&m, &reply.sender) == Some(true) {
            return Err(Why::Gone);
        }
    }
}

/// Take the dialog away. (Whether it is, nobody waits for.)
fn end(bus: &mut Bus, portal: &str, request: &str) {
    let _ = bus.send(&Head { to: portal, path: request, interface: REQUEST, member: "Close", ..Default::default() }, &[], None);
}

/// Whether the portal's name is no longer `portal`'s.
fn gone(m: &Message, portal: &str) -> Option<bool> {
    let mut b = m.body();
    let (name, old, new) = (b.str()?, b.str()?, b.str()?);
    Some(name == PORTAL && old == portal && new != portal)
}

/// What the request's end says: how it ended, the file, the filter picked.
pub fn response(m: &Message, filters: &[Filter]) -> Option<(u32, Option<PathBuf>, Option<usize>)> {
    if m.signature != "ua{sv}" {
        return None;
    }
    let mut b = m.body();
    let (how, mut path, mut filter) = (b.u32()?, None, None);
    let end = b.array(8)?;
    while b.more(end) {
        b.pad(8)?;
        match (b.str()?, b.signature()?) {
            ("uris", "as") => {
                let end = b.array(4)?;
                while b.more(end) {
                    let uri = b.str()?;
                    path = path.or_else(|| bus::path(uri));
                }
            }
            ("current_filter", "(sa(us))") => {
                let (label, globs) = taken(&mut b)?;
                let same = |f: &Filter| label == short(&f.label) && globs == f.patterns.iter().map(|p| glob(p)).collect::<Vec<_>>();
                filter = filters.iter().position(same).or_else(|| filters.iter().position(|f| label == short(&f.label)));
            }
            (_, other) => b.skip(other)?,
        }
    }
    Some((how, path, filter))
}

/// A folder's name, whatever bytes it has, with a NUL behind it.
fn in_folder(o: &mut Out, folder: &Path) {
    let name = folder.as_os_str().as_bytes();
    if name.starts_with(b"/") {
        o.entry("current_folder", "ay", |o| o.array(1, |o| o.0.extend(name.iter().chain(&[0]))));
    }
}

fn put(o: &mut Out, f: &Filter) {
    o.pad(8);
    o.str(&plain(&short(&f.label)));
    o.array(8, |o| {
        for p in &f.patterns {
            o.pad(8);
            // (0: a pattern; 1 would be a MIME type.)
            o.u32(0);
            o.str(&glob(p));
        }
    });
}

fn taken<'a>(b: &mut In<'a>) -> Option<(&'a str, Vec<String>)> {
    b.pad(8)?;
    let (label, end) = (b.str()?, b.array(8)?);
    let mut globs = Vec::new();
    while b.more(end) {
        b.pad(8)?;
        b.u32()?;
        globs.push(b.str()?.to_string());
    }
    Some((label, globs))
}

/// The bus closes the line on a text with a NUL in it.
fn plain(text: &str) -> String {
    text.replace('\0', "")
}

/// A pattern for a system where `.JPG` isn't `.jpg`; `*.*` is every file here too.
fn glob(pattern: &str) -> String {
    if pattern == "*.*" {
        return "*".into();
    }
    let mut out = String::new();
    for c in pattern.chars().filter(|c| *c != '\0') {
        if c.is_ascii_alphabetic() {
            out.extend(['[', c.to_ascii_lowercase(), c.to_ascii_uppercase(), ']']);
        } else {
            out.push(c);
        }
    }
    out
}
