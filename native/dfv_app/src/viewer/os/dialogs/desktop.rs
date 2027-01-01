//! A desktop for the tests: a session bus of their own (dbus-daemon with a
//! configuration that starts nobody, so nothing of the user's), and on it a portal
//! and a file manager that do what the test says. The bus checks every message, so
//! what the viewer sends is right by its reading too, not only by ours.

use std::collections::VecDeque;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::bus::{Addresses, Bus, Head, In, Message, Out, Why, CALL, ERROR, REPLY, SIGNAL, TEST_BUS};
use super::portal::{OBJECT, PORTAL};

pub const FILES: &str = "org.freedesktop.FileManager1";
const SECOND: Duration = Duration::from_secs(1);

/// What becomes of a question.
#[derive(Clone, Debug)]
pub enum Does {
    /// The user picks the file of this name in the folder it began in (or, from the
    /// root on, any), and with Some the filter at that place.
    Pick(Vec<u8>, Option<usize>),
    /// The same with one of the question's own filters, whichever those are.
    As(Vec<u8>, usize),
    /// The answer has these for its files.
    Uris(Vec<String>),
    /// It ends without one: 1 the user closed it, 2 "in some other way".
    End(u32),
    /// Another answer than the kind it should be.
    Odd,
    /// The call is refused with this error.
    Refuse(&'static str),
    /// The call is never answered.
    Mute,
    /// The dialog stays open.
    Open,
    /// The portal goes once the dialog is open, or before it has answered the call.
    Die,
    DieFirst,
}

/// A question as the portal got it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Got {
    pub member: String,
    pub parent: String,
    pub title: String,
    pub modal: bool,
    pub folder: Option<Vec<u8>>,
    pub name: Option<String>,
    pub filters: Vec<(String, Vec<String>)>,
    pub filter: Option<(String, Vec<String>)>,
}

#[derive(Default)]
pub struct State {
    /// What it does with the next questions, each after so long. (None left: `End(1)`.)
    pub does: VecDeque<(Duration, Does)>,
    /// What it does with every question of this title, whatever is next.
    pub titled: Vec<(String, Does)>,
    /// How long it takes to answer a call: the bus has to start it.
    pub slow: Duration,
    pub got: Vec<Got>,
    /// Requests the viewer closed.
    pub closed: u32,
    /// What the file manager was to show; how the portal was asked to open something,
    /// and what the open file is that came with it (`which`).
    pub shown: Vec<String>,
    pub opened: Vec<(String, (u64, u64))>,
    /// The file manager refuses, and the portal is one that has no `OpenDirectory` yet.
    pub no_files: bool,
    pub old: bool,
}

pub struct Desktop {
    pub dir: PathBuf,
    daemon: Child,
    state: Arc<Mutex<State>>,
    server: Option<(UnixStream, JoinHandle<()>)>,
}

impl Desktop {
    /// The bus, and on it whoever has these names. None: this PC has no dbus-daemon.
    pub fn start(test: &str, names: &'static [&'static str]) -> Option<Desktop> {
        let dir = std::env::temp_dir().join(format!("dfv-desk-{test}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("bus.conf");
        std::fs::write(
            &config,
            format!(
                "<busconfig><type>session</type><listen>unix:path={}/bus</listen><auth>EXTERNAL</auth>\
                 <policy context=\"default\"><allow send_destination=\"*\"/><allow receive_sender=\"*\"/><allow own=\"*\"/></policy></busconfig>",
                dir.display()
            ),
        )
        .unwrap();
        let mut start = Command::new("dbus-daemon");
        start.arg(format!("--config-file={}", config.display())).args(["--nofork", "--nopidfile", "--print-address=1"]);
        start.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        // SAFETY: one call of the system's between fork and exec: it goes with this thread.
        unsafe {
            start.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            })
        };
        let mut daemon = match start.spawn() {
            Ok(d) => d,
            Err(e) => {
                eprintln!("no dbus-daemon here ({e}): skipped");
                return None;
            }
        };
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(daemon.stdout.take().unwrap()), &mut line).unwrap();
        assert!(line.starts_with("unix:path="), "{line}");
        TEST_BUS.set(Some(line.trim().into()));
        let mut desktop = Desktop { dir, daemon, state: Default::default(), server: None };
        desktop.serve(names);
        Some(desktop)
    }

    /// Have these names answered for from now on.
    pub fn serve(&mut self, names: &'static [&'static str]) {
        self.leave();
        if names.is_empty() {
            return;
        }
        let (stop, stopped) = UnixStream::pair().unwrap();
        let at = Addresses::of(TEST_BUS.with_borrow(Clone::clone), None);
        let (ready, is_ready) = channel();
        let state = self.state.clone();
        let serves = move || {
            let mut bus = Bus::session(&at, Some(stopped), 5 * SECOND).unwrap();
            bus.files = Some(VecDeque::new());
            for name in names {
                let mut body = Out::default();
                body.str(name);
                body.u32(4);
                let head = Head {
                    to: "org.freedesktop.DBus",
                    path: "/org/freedesktop/DBus",
                    interface: "org.freedesktop.DBus",
                    member: "RequestName",
                    signature: "su",
                    ..Default::default()
                };
                // (3: somebody has it. The bus may not have seen yet that whoever had it before is gone.)
                let began = std::time::Instant::now();
                let got = loop {
                    let got = bus.call(&head, &body.0, None, 5 * SECOND).unwrap().body().u32();
                    if got != Some(3) || began.elapsed() > 5 * SECOND {
                        break got;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                };
                assert_eq!(got, Some(1), "{name}");
            }
            ready.send(()).unwrap();
            serve(&mut bus, &state);
        };
        let thread = std::thread::Builder::new().name("fake".into()).spawn(serves).unwrap();
        is_ready.recv().unwrap();
        self.server = Some((stop, thread));
    }

    /// Whoever had the names goes.
    pub fn leave(&mut self) {
        if let Some((stop, thread)) = self.server.take() {
            drop(stop);
            thread.join().expect("the fake desktop made no mistake");
        }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn next(&self, late: Duration, does: Does) {
        self.state().does.push_back((late, does));
    }

    /// The bus itself goes.
    pub fn kill(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.kill();
        self.leave();
        TEST_BUS.set(None);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn serve(bus: &mut Bus, state: &Mutex<State>) {
    /// A question that is to end: when, whose, its request, what it was, how.
    type Due = (Instant, String, String, Got, Does);
    let mut due: Vec<Due> = Vec::new();
    let mut requests = 0;
    loop {
        due.sort_by_key(|d| d.0);
        if due.first().is_some_and(|d| d.0 <= Instant::now()) {
            let (_, to, request, got, does) = due.remove(0);
            if matches!(does, Does::Die) {
                return;
            }
            let body = answer(got, &does);
            let head = Head { kind: SIGNAL, to: &to, path: &request, interface: "org.freedesktop.portal.Request", member: "Response", signature: "ua{sv}", ..Default::default() };
            let _ = bus.send(&head, &body.0, None);
            continue;
        }
        let m = match bus.next(due.first().map(|d| d.0)) {
            Ok(m) => m,
            Err(Why::Silent) => continue,
            Err(_) => return,
        };
        if m.kind != CALL {
            continue;
        }
        let lock = || state.lock().unwrap_or_else(|p| p.into_inner());
        if m.interface == "org.freedesktop.portal.FileChooser" {
            let slow = lock().slow;
            std::thread::sleep(slow);
        }
        let mut state = lock();
        let done = |bus: &mut Bus, signature: &str, body: &[u8]| {
            let _ = bus.send(&Head { kind: REPLY, to: &m.sender, reply_to: m.serial, signature, ..Default::default() }, body, None);
        };
        let refused = |bus: &mut Bus, error: &str| {
            let mut words = Out::default();
            words.str("Not today.");
            let _ = bus.send(&Head { kind: ERROR, to: &m.sender, error, reply_to: m.serial, signature: "s", ..Default::default() }, &words.0, None);
        };
        match &*m.member {
            "OpenFile" | "SaveFile" if m.interface == "org.freedesktop.portal.FileChooser" => {
                assert_eq!((&*m.path, &*m.signature), (OBJECT, "ssa{sv}"));
                let (token, got) = question(&m).expect("a question as the portal has it");
                let asked = got.clone();
                let titled = state.titled.iter().find(|t| t.0 == got.title).map(|t| (Duration::ZERO, t.1.clone()));
                state.got.push(got);
                let (late, does) = titled.or_else(|| state.does.pop_front()).unwrap_or((Duration::ZERO, Does::End(1)));
                match does {
                    Does::Mute => continue,
                    Does::DieFirst => return,
                    Does::Refuse(error) => refused(bus, error),
                    Does::Odd if requests % 2 == 0 => done(bus, "", &[]),
                    _ => {
                        let who = m.sender.trim_start_matches(':').replace('.', "_");
                        let request = format!("{OBJECT}/request/{who}/{token}");
                        let mut path = Out::default();
                        path.str(&request);
                        done(bus, "o", &path.0);
                        if !matches!(does, Does::Open) {
                            due.push((Instant::now() + late, m.sender.clone(), request, asked, does));
                        }
                    }
                }
                requests += 1;
            }
            "Close" if m.interface == "org.freedesktop.portal.Request" => {
                state.closed += 1;
                due.retain(|d| d.2 != m.path);
            }
            "ShowItems" if !state.no_files => {
                assert_eq!((&*m.path, &*m.interface, &*m.signature), ("/org/freedesktop/FileManager1", FILES, "ass"));
                let mut b = m.body();
                let end = b.array(4).unwrap();
                while b.more(end) {
                    state.shown.push(b.str().unwrap().into());
                }
                done(bus, "", &[]);
            }
            what @ ("OpenFile" | "OpenDirectory") if m.interface == "org.freedesktop.portal.OpenURI" => {
                assert_eq!(&*m.signature, "sha{sv}");
                let file = bus.files.as_mut().and_then(VecDeque::pop_front).expect("an open file with it");
                if state.old && what == "OpenDirectory" {
                    refused(bus, "org.freedesktop.DBus.Error.UnknownMethod");
                    continue;
                }
                state.opened.push((what.into(), which(std::fs::File::from(file).metadata().unwrap())));
                let mut path = Out::default();
                path.str("/org/freedesktop/portal/desktop/request/x/y");
                done(bus, "o", &path.0);
            }
            _ => refused(bus, "org.freedesktop.DBus.Error.UnknownMethod"),
        }
    }
}

/// The options of a call, one by one, by their names.
fn question(m: &Message) -> Option<(String, Got)> {
    let mut b = m.body();
    let mut got = Got { member: m.member.clone(), parent: b.str()?.into(), title: b.str()?.into(), ..Default::default() };
    let mut token = None;
    let end = b.array(8)?;
    let filter = |b: &mut In| {
        b.pad(8)?;
        let (label, end) = (b.str()?.to_string(), b.array(8)?);
        let mut globs = Vec::new();
        while b.more(end) {
            b.pad(8)?;
            assert_eq!(b.u32()?, 0);
            globs.push(b.str()?.to_string());
        }
        Some((label, globs))
    };
    while b.more(end) {
        b.pad(8)?;
        match (b.str()?, b.signature()?) {
            ("handle_token", "s") => token = Some(b.str()?.to_string()),
            ("modal", "b") => got.modal = b.u32()? == 1,
            ("current_folder", "ay") => {
                let end = b.array(1)?;
                let mut name = Vec::new();
                while b.more(end) {
                    name.push(b.byte()?);
                }
                assert_eq!(name.pop(), Some(0), "a NUL ends it");
                got.folder = Some(name);
            }
            ("current_name", "s") => got.name = Some(b.str()?.into()),
            ("filters", "a(sa(us))") => {
                let end = b.array(8)?;
                while b.more(end) {
                    got.filters.push(filter(&mut b)?);
                }
            }
            ("current_filter", "(sa(us))") => got.filter = Some(filter(&mut b)?),
            other => panic!("an option the portal doesn't know: {other:?}"),
        }
    }
    // (Of letters, digits and `_`: it becomes a part of the request's path.)
    let token = token.filter(|t| !t.is_empty() && t.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))?;
    Some((token, got))
}

/// What the request's end says. (The filter goes back as it came, as portals have it.)
fn answer(got: Got, does: &Does) -> Out {
    let mut o = Out::default();
    let uris = match does {
        Does::Pick(name, _) if name.starts_with(b"/") => vec![by_glib(name)],
        Does::Pick(name, _) | Does::As(name, _) => vec![by_glib(&[&got.folder.unwrap_or_default(), &b"/"[..], name].concat())],
        Does::Uris(all) => all.clone(),
        _ => Vec::new(),
    };
    o.u32(if let Does::End(n) = does { *n } else { 0 });
    o.array(8, |o| {
        // (Something the viewer has no use for comes first.)
        o.entry("choices", "a(ss)", |o| {
            o.array(8, |o| {
                o.pad(8);
                o.str("encoding");
                o.str("utf8");
            })
        });
        if !matches!(does, Does::End(_) | Does::Odd) {
            o.entry("uris", "as", |o| o.array(4, |o| uris.iter().for_each(|u| o.str(u))));
        }
        let filter = match does {
            Does::Pick(_, Some(n)) => Some((["PNG (*.png)", "JPEG (*.jpg *.jpeg)", "All files"][*n].to_string(), vec![])),
            Does::As(_, n) => Some(got.filters[*n].clone()),
            _ => None,
        };
        if let Some((label, globs)) = filter {
            o.entry("current_filter", "(sa(us))", |o| {
                o.pad(8);
                o.str(&label);
                o.array(8, |o| {
                    for g in &globs {
                        o.pad(8);
                        o.u32(0);
                        o.str(g);
                    }
                });
            });
        }
        o.entry("writable", "b", |o| o.u32(1));
    });
    o
}

/// A file's URI as GLib writes it, which leaves more as it is than the viewer does.
pub fn by_glib(name: &[u8]) -> String {
    let plain = |c: &u8| c.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/".contains(c);
    let one = |c: &u8| if plain(c) { (*c as char).to_string() } else { format!("%{c:02x}") };
    format!("file://{}", name.iter().map(one).collect::<String>())
}

/// The name a URI has, read as strictly as can be: only what may stand in one, and
/// `file:///`.
pub fn strictly(uri: &str) -> Vec<u8> {
    let rest = uri.strip_prefix("file://").expect(uri).as_bytes();
    let (mut out, mut at) = (Vec::new(), 0);
    while at < rest.len() {
        if rest[at] == b'%' {
            out.push(u8::from_str_radix(std::str::from_utf8(&rest[at + 1..at + 3]).unwrap(), 16).unwrap());
            at += 3;
        } else {
            assert!(rest[at].is_ascii_alphanumeric() || b"-._~/".contains(&rest[at]), "{uri}");
            out.push(rest[at]);
            at += 1;
        }
    }
    out
}

/// A thousand names of all the bytes a name can have on Linux, the difficult ones first.
pub fn names() -> Vec<Vec<u8>> {
    let bad: [&[u8]; 28] = [
        b"--help", b"-", b"a;b", b"a b", b" ", b"$(touch dfv-was-here)", b"`touch dfv-was-here`", b"&", b"|cat", b">x", b"new\nline", b"\n", b"\r\n",
        b"%41", b"100%", b"%", b"#1", b"what?", b"'", b"\"", b"\\", b"\xff\xfe", b"*.*", b"~", b"file:", b"\xc3\xa4\xe2\x82\xac.png", b"\x7f\x01", b"...",
    ];
    let mut all: Vec<Vec<u8>> = bad.iter().map(|n| n.to_vec()).collect();
    // Every byte once, but for NUL and `/`.
    let bytes: Vec<u8> = (1..=255).filter(|b| *b != b'/').collect();
    all.extend(bytes.chunks(100).map(<[u8]>::to_vec));
    let mut seed = 0x1234_5678_9ABC_DEF1u64;
    while all.len() < 1000 {
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 20) as usize
        };
        let n = 1 + next() % 60;
        let name: Vec<u8> = (0..n).map(|_| bytes[next() % bytes.len()]).collect();
        if name != b"." && name != b".." && !all.contains(&name) {
            all.push(name);
        }
    }
    all
}

/// The last part of a path, byte for byte.
pub fn last(path: &Path) -> &[u8] {
    path.file_name().unwrap().as_bytes()
}

/// Which file it is, whatever its name.
pub fn which(file: std::fs::Metadata) -> (u64, u64) {
    (file.dev(), file.ino())
}

/// `read`, and the open file that comes with it.
pub fn read_with(sock: &UnixStream, some: &mut [u8], files: &mut VecDeque<OwnedFd>) -> std::io::Result<usize> {
    // SAFETY: room for the bytes and for one file's number, both ours; the number is
    // a file of ours from then on.
    unsafe {
        let mut piece = libc::iovec { iov_base: some.as_mut_ptr().cast(), iov_len: some.len() };
        let mut room = [0u64; 4];
        let mut m: libc::msghdr = std::mem::zeroed();
        (m.msg_iov, m.msg_iovlen, m.msg_control, m.msg_controllen) = (&mut piece, 1, room.as_mut_ptr().cast(), libc::CMSG_SPACE(4) as _);
        let n = libc::recvmsg(sock.as_raw_fd(), &mut m, libc::MSG_CMSG_CLOEXEC);
        let n = usize::try_from(n).map_err(|_| std::io::Error::last_os_error())?;
        assert_eq!(m.msg_flags & libc::MSG_CTRUNC, 0, "more than one file");
        let c = libc::CMSG_FIRSTHDR(&m);
        if !c.is_null() && (*c).cmsg_type == libc::SCM_RIGHTS {
            files.push_back(OwnedFd::from_raw_fd(libc::CMSG_DATA(c).cast::<i32>().read_unaligned()));
        }
        Ok(n)
    }
}

/// How many files and threads this process has.
pub fn held() -> (usize, usize) {
    let count = |what: &str| std::fs::read_dir(format!("/proc/self/{what}")).unwrap().count();
    (count("fd"), count("task"))
}

/// Who is there, for `Desktop::start` and `serve`.
pub const ALL: &[&str] = &[PORTAL, FILES];
pub const ONLY_PORTAL: &[&str] = &[PORTAL];
