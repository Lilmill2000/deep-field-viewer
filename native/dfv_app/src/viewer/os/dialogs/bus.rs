//! D-Bus, as much of it as the viewer needs: one call at a time to the desktop's
//! portal or its file manager, and the signals that follow. No crate: rfd's own
//! wants libdbus on the PC, waits without an end and can't be told to stop; what
//! is needed is less than another crate would bring.
//!
//! A `Bus` is a connection of its own, for one question, on a thread of its own.
//! It can be given up from outside at any time (`stop`), nothing it waits for has
//! no limit but the user, and what comes is checked at every byte: whoever is on
//! the bus may have sent it.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Why nothing came of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// There is no session bus, or it lets nobody in.
    NoBus,
    /// Nobody on this desktop does it.
    Nobody,
    /// Whoever was asked said nothing in the time given.
    Silent,
    /// They have gone before they answered, or the bus has.
    Gone,
    /// What they said can't be read.
    Rubbish,
    /// They said no: why, in their words.
    Refused(String),
    /// The viewer doesn't want to know any more.
    GivenUp,
}

const BUS: &str = "org.freedesktop.DBus";
/// No answer the viewer waits for is anywhere near as large.
const MOST: usize = 1 << 20;

// ------------------------------------------------------------------ what is said

/// The values of a message, one after another, each at its place.
#[derive(Default)]
pub struct Out(pub Vec<u8>);

impl Out {
    pub fn pad(&mut self, to: usize) {
        self.0.resize(self.0.len().next_multiple_of(to), 0);
    }

    pub fn u32(&mut self, n: u32) {
        self.pad(4);
        self.0.extend(n.to_le_bytes());
    }

    /// A string or an object's path. (Neither may have a NUL in it.)
    pub fn str(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.0.extend(s.as_bytes());
        self.0.push(0);
    }

    pub fn signature(&mut self, s: &str) {
        self.0.push(s.len() as u8);
        self.0.extend(s.as_bytes());
        self.0.push(0);
    }

    /// An array: `items` puts them down, each beginning at a multiple of `align`.
    pub fn array(&mut self, align: usize, items: impl FnOnce(&mut Out)) {
        self.u32(0);
        let at = self.0.len();
        self.pad(align);
        let start = self.0.len();
        items(self);
        let n = (self.0.len() - start) as u32;
        self.0[at - 4..at].copy_from_slice(&n.to_le_bytes());
    }

    /// One of a dictionary `a{sv}`.
    pub fn entry(&mut self, key: &str, signature: &str, value: impl FnOnce(&mut Out)) {
        self.pad(8);
        self.str(key);
        self.signature(signature);
        value(self);
    }
}

/// The values of a message that came. None: it isn't what its signature says.
pub struct In<'a> {
    data: &'a [u8],
    at: usize,
    big: bool,
}

#[cfg(test)]
pub fn reader(data: &[u8]) -> In<'_> {
    In { data, at: 0, big: false }
}

impl<'a> In<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let got = self.data.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(got)
    }

    pub fn pad(&mut self, to: usize) -> Option<()> {
        self.at = self.at.next_multiple_of(to);
        (self.at <= self.data.len()).then_some(())
    }

    pub fn byte(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    pub fn u32(&mut self) -> Option<u32> {
        self.pad(4)?;
        let b = self.take(4)?.try_into().ok()?;
        Some(if self.big { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) })
    }

    pub fn str(&mut self) -> Option<&'a str> {
        let n = self.u32()? as usize;
        self.ended(n)
    }

    pub fn signature(&mut self) -> Option<&'a str> {
        let n = self.byte()? as usize;
        self.ended(n)
    }

    fn ended(&mut self, n: usize) -> Option<&'a str> {
        let s = std::str::from_utf8(self.take(n)?).ok()?;
        (self.byte()? == 0).then_some(s)
    }

    /// An array begins: where it ends.
    pub fn array(&mut self, align: usize) -> Option<usize> {
        let n = self.u32()? as usize;
        self.pad(align)?;
        self.at.checked_add(n).filter(|end| *end <= self.data.len())
    }

    /// Whether the array that ends at `end` has another item.
    pub fn more(&self, end: usize) -> bool {
        self.at < end
    }

    /// Past the values of `signature`.
    pub fn skip(&mut self, signature: &str) -> Option<()> {
        self.skip_all(signature.as_bytes(), 0)
    }

    fn skip_all(&mut self, mut signature: &[u8], depth: u32) -> Option<()> {
        while !signature.is_empty() {
            let (one, rest) = signature.split_at(first(signature, 0)?);
            match one[0] {
                b'y' => drop(self.byte()?),
                b'n' | b'q' => {
                    self.pad(2)?;
                    self.take(2)?;
                }
                b'b' | b'i' | b'u' | b'h' => drop(self.u32()?),
                b'x' | b't' | b'd' => {
                    self.pad(8)?;
                    self.take(8)?;
                }
                b's' | b'o' => drop(self.str()?),
                b'g' => drop(self.signature()?),
                b'v' if depth < 32 => {
                    let inside = self.signature()?;
                    self.skip_all(inside.as_bytes(), depth + 1)?;
                }
                b'a' => self.at = self.array(align_of(one[1]))?,
                b'(' | b'{' if depth < 32 => {
                    self.pad(8)?;
                    self.skip_all(&one[1..one.len() - 1], depth + 1)?;
                }
                _ => return None,
            }
            signature = rest;
        }
        Some(())
    }
}

/// How long the first whole type of a signature is.
fn first(signature: &[u8], depth: u32) -> Option<usize> {
    match *signature.first()? {
        b'a' if depth < 32 => Some(1 + first(&signature[1..], depth + 1)?),
        open @ (b'(' | b'{') if depth < 32 => {
            let close = if open == b'(' { b')' } else { b'}' };
            let mut at = 1;
            while *signature.get(at)? != close {
                at += first(&signature[at..], depth + 1)?;
            }
            (at > 1).then_some(at + 1)
        }
        c => b"ybnqiuxtdsoghv".contains(&c).then_some(1),
    }
}

/// What the values of a type begin at multiples of.
fn align_of(kind: u8) -> usize {
    match kind {
        b'y' | b'g' | b'v' => 1,
        b'n' | b'q' => 2,
        b'x' | b't' | b'd' | b'(' | b'{' => 8,
        _ => 4,
    }
}

// ------------------------------------------------------------------ messages

pub const CALL: u8 = 1;
pub const REPLY: u8 = 2;
pub const ERROR: u8 = 3;
pub const SIGNAL: u8 = 4;

/// Whom a message is for and what it is about. Empty: not said.
#[derive(Clone, Copy, Debug, Default)]
pub struct Head<'a> {
    pub kind: u8,
    pub to: &'a str,
    pub path: &'a str,
    pub interface: &'a str,
    pub member: &'a str,
    pub error: &'a str,
    pub reply_to: u32,
    pub signature: &'a str,
}

/// A message that came, its values still in it.
#[derive(Clone, Debug, Default)]
pub struct Message {
    pub kind: u8,
    pub serial: u32,
    pub reply_to: u32,
    pub sender: String,
    pub path: String,
    pub interface: String,
    pub member: String,
    pub error: String,
    pub signature: String,
    data: Vec<u8>,
    body: usize,
    big: bool,
}

impl Message {
    pub fn body(&self) -> In<'_> {
        In { data: &self.data[self.body..], at: 0, big: self.big }
    }

    /// How long the message at the front of `data` is; None: it isn't there yet.
    pub fn length(data: &[u8]) -> Option<Result<usize, Why>> {
        let mut head = In { data: data.get(..16)?, at: 4, big: data[0] == b'B' };
        if !matches!(data[0], b'l' | b'B') || data[3] != 1 {
            return Some(Err(Why::Rubbish));
        }
        let (body, _, fields) = (head.u32()? as usize, head.u32()?, head.u32()? as usize);
        if body.max(fields) > MOST {
            return Some(Err(Why::Rubbish));
        }
        Some(Ok((16 + fields).next_multiple_of(8) + body))
    }

    /// (`data` is as long as `length` says.)
    pub fn read(data: Vec<u8>) -> Option<Message> {
        let mut m = Message { kind: data[1], big: data[0] == b'B', ..Default::default() };
        let mut head = In { data: &data, at: 8, big: m.big };
        m.serial = head.u32()?;
        let end = head.array(8)?;
        while head.more(end) {
            head.pad(8)?;
            let field = head.byte()?;
            match (field, head.signature()?) {
                (1, "o") => m.path = head.str()?.into(),
                (2, "s") => m.interface = head.str()?.into(),
                (3, "s") => m.member = head.str()?.into(),
                (4, "s") => m.error = head.str()?.into(),
                (5, "u") => m.reply_to = head.u32()?,
                (7, "s") => m.sender = head.str()?.into(),
                (8, "g") => m.signature = head.signature()?.into(),
                (_, other) => head.skip(other)?,
            }
        }
        head.pad(8)?;
        m.body = head.at;
        m.data = data;
        Some(m)
    }

    /// An error as the viewer has it.
    fn why(&self) -> Why {
        let name = self.error.strip_prefix("org.freedesktop.DBus.Error.").unwrap_or(&self.error);
        match name {
            "ServiceUnknown" | "NameHasNoOwner" | "UnknownMethod" | "UnknownInterface" | "UnknownObject" => Why::Nobody,
            "NoReply" | "Disconnected" => Why::Gone,
            "TimedOut" | "Timeout" => Why::Silent,
            // (It was to be started for this, and couldn't be.)
            n if n.starts_with("Spawn.") || n.starts_with("org.freedesktop.systemd1.") => Why::Nobody,
            _ => {
                let words = self.signature.starts_with('s').then(|| self.body().str()).flatten().unwrap_or("").trim();
                Why::Refused(if words.is_empty() { self.error.clone() } else { words.into() })
            }
        }
    }
}

/// A message as it goes over the line; `file`: with one open file.
pub fn written(head: &Head, serial: u32, body: &[u8], file: bool) -> Vec<u8> {
    let mut o = Out(vec![b'l', if head.kind == 0 { CALL } else { head.kind }, 0, 1]);
    o.u32(body.len() as u32);
    o.u32(serial);
    o.array(8, |o| {
        let mut field = |code: u8, signature: &str, value: &mut dyn FnMut(&mut Out)| {
            o.pad(8);
            o.0.push(code);
            o.signature(signature);
            value(o);
        };
        for (code, signature, text) in
            [(1, "o", head.path), (2, "s", head.interface), (3, "s", head.member), (4, "s", head.error), (6, "s", head.to)]
        {
            if !text.is_empty() {
                field(code, signature, &mut |o| o.str(text));
            }
        }
        if head.reply_to != 0 {
            field(5, "u", &mut |o| o.u32(head.reply_to));
        }
        if !head.signature.is_empty() {
            field(8, "g", &mut |o| o.signature(head.signature));
        }
        if file {
            field(9, "u", &mut |o| o.u32(1));
        }
    });
    o.pad(8);
    o.0.extend(body);
    o.0
}

// ------------------------------------------------------------------ the connection

/// Where the session's bus may be, in the order to try.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Addresses(pub Vec<Vec<u8>>);

#[cfg(test)]
thread_local! {
    /// The tests' own bus. Never the user's: without this there is none.
    pub static TEST_BUS: std::cell::RefCell<Option<OsString>> = const { std::cell::RefCell::new(None) };
}

/// As the environment has it now.
#[cfg(not(test))]
pub fn addresses() -> Addresses {
    Addresses::of(std::env::var_os("DBUS_SESSION_BUS_ADDRESS"), std::env::var_os("XDG_RUNTIME_DIR"))
}

#[cfg(test)]
pub fn addresses() -> Addresses {
    Addresses::of(TEST_BUS.with_borrow(Clone::clone), None)
}

impl Addresses {
    /// `named` is a list as in `DBUS_SESSION_BUS_ADDRESS`; without one the bus is
    /// where systemd has it. (The socket's name as the system takes it: one that
    /// begins with a NUL is no file.)
    pub fn of(named: Option<OsString>, runtime: Option<OsString>) -> Addresses {
        let there = runtime.filter(|r| !r.is_empty()).map(|r| Path::new(&r).join("bus").into_os_string().into_vec());
        let Some(named) = named.filter(|n| !n.is_empty()) else { return Addresses(there.into_iter().collect()) };
        let mut all = Vec::new();
        for one in named.as_bytes().split(|c| *c == b';') {
            let Some(keys) = one.strip_prefix(b"unix:") else { continue };
            for pair in keys.split(|c| *c == b',') {
                let at = pair.iter().position(|c| *c == b'=').unwrap_or(pair.len());
                let (key, value) = (&pair[..at], unescaped(pair.get(at + 1..).unwrap_or_default()));
                match (key, value.filter(|v| !v.is_empty())) {
                    (b"path", Some(v)) => all.push(v),
                    (b"abstract", Some(v)) => all.push([&[0], &v[..]].concat()),
                    (b"runtime", Some(_)) => all.extend(there.clone()),
                    _ => {}
                }
            }
        }
        Addresses(all)
    }
}

/// `%41` is `A`. None: it isn't written right.
fn unescaped(text: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some((c, after)) = rest.split_first() {
        rest = after;
        if *c == b'%' {
            let digits = std::str::from_utf8(rest.get(..2)?).ok()?;
            // (`from_str_radix` takes a sign, too.)
            out.push(u8::from_str_radix(digits, 16).ok().filter(|_| digits.as_bytes()[0] != b'+')?);
            rest = &rest[2..];
        } else {
            out.push(*c);
        }
    }
    Some(out)
}

pub struct Bus {
    sock: UnixStream,
    /// Something to read there, or its other end gone: give up.
    stop: Option<UnixStream>,
    /// What has come and isn't taken yet.
    data: Vec<u8>,
    serial: u32,
    /// Its name on the bus (":1.42").
    pub name: String,
    /// Signals that came while an answer was waited for.
    heard: VecDeque<Message>,
    /// The tests' own portal takes the open files that come. (To the viewer none do.)
    #[cfg(test)]
    pub files: Option<VecDeque<OwnedFd>>,
}

impl Bus {
    /// Join the session's bus. `limit` is for all of that.
    pub fn session(at: &Addresses, stop: Option<UnixStream>, limit: Duration) -> Result<Bus, Why> {
        let until = Instant::now() + limit;
        for address in &at.0 {
            let Ok(sock) = connect(address, limit) else { continue };
            let mut bus = Bus {
                sock,
                stop,
                data: Vec::new(),
                serial: 0,
                name: String::new(),
                heard: VecDeque::new(),
                #[cfg(test)]
                files: None,
            };
            return match bus.join(until) {
                Err(Why::Gone) => Err(Why::NoBus),
                Err(why) => Err(why),
                Ok(()) => Ok(bus),
            };
        }
        Err(Why::NoBus)
    }

    /// Who this is, then the bus's own first call.
    fn join(&mut self, until: Instant) -> Result<(), Why> {
        // SAFETY: only a number.
        let user = unsafe { libc::getuid() }.to_string();
        let user: String = user.bytes().map(|b| format!("{b:02x}")).collect();
        self.write(format!("\0AUTH EXTERNAL {user}\r\n").as_bytes(), None)?;
        if !self.line(until)?.starts_with("OK ") {
            return Err(Why::NoBus);
        }
        // (A bus that passes no open files says so with an error, and a call with
        // one is refused then.)
        self.write(b"NEGOTIATE_UNIX_FD\r\n", None)?;
        self.line(until)?;
        self.write(b"BEGIN\r\n", None)?;
        let left = until.saturating_duration_since(Instant::now());
        let m = self.call(&Head { to: BUS, path: "/org/freedesktop/DBus", interface: BUS, member: "Hello", ..Default::default() }, &[], None, left)?;
        self.name = m.body().str().ok_or(Why::Rubbish)?.into();
        Ok(())
    }

    fn line(&mut self, until: Instant) -> Result<String, Why> {
        loop {
            if let Some(n) = self.data.windows(2).position(|w| w == b"\r\n") {
                let line = self.data.drain(..n + 2).take(n).collect();
                return String::from_utf8(line).map_err(|_| Why::Rubbish);
            }
            if self.data.len() > 4096 {
                return Err(Why::Rubbish);
            }
            self.more(Some(until))?;
        }
    }

    /// Wait for more to have come. No `until`: as long as it takes.
    fn more(&mut self, until: Option<Instant>) -> Result<(), Why> {
        loop {
            let one = |s: Option<&UnixStream>| libc::pollfd { fd: s.map_or(-1, AsRawFd::as_raw_fd), events: libc::POLLIN, revents: 0 };
            let mut two = [one(Some(&self.sock)), one(self.stop.as_ref())];
            let left = until.map(|t| t.saturating_duration_since(Instant::now()));
            let ms = left.map_or(-1, |l| l.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32);
            // SAFETY: two of ours, for as long as it takes.
            let n = unsafe { libc::poll(two.as_mut_ptr(), 2, ms) };
            if two[1].revents != 0 {
                return Err(Why::GivenUp);
            }
            if n > 0 {
                break;
            }
            if n == 0 && ms == 0 {
                return Err(Why::Silent);
            }
            if n < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return Err(Why::Gone);
            }
        }
        let mut some = [0; 8192];
        match self.read(&mut some) {
            Ok(0) => Err(Why::Gone),
            Ok(n) => {
                self.data.extend(&some[..n]);
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Ok(()),
            Err(_) => Err(Why::Gone),
        }
    }

    fn read(&mut self, some: &mut [u8]) -> std::io::Result<usize> {
        #[cfg(test)]
        if let Some(files) = &mut self.files {
            return super::desktop::read_with(&self.sock, some, files);
        }
        (&self.sock).read(some)
    }

    fn write(&mut self, bytes: &[u8], file: Option<BorrowedFd>) -> Result<(), Why> {
        // (It takes some seconds at most: `connect` has set that.)
        let mut rest = bytes;
        if let Some(file) = file {
            let n = send_with(&self.sock, bytes, file).map_err(|_| Why::Gone)?;
            rest = &bytes[n..];
        }
        (&self.sock).write_all(rest).map_err(|e| if e.kind() == std::io::ErrorKind::WouldBlock { Why::Silent } else { Why::Gone })
    }

    /// Send a message, with an open file for its `h` of 0: its number.
    pub fn send(&mut self, head: &Head, body: &[u8], file: Option<BorrowedFd>) -> Result<u32, Why> {
        self.serial += 1;
        self.write(&written(head, self.serial, body, file.is_some()), file)?;
        Ok(self.serial)
    }

    /// Send a call and wait for its answer.
    pub fn call(&mut self, head: &Head, body: &[u8], file: Option<BorrowedFd>, limit: Duration) -> Result<Message, Why> {
        let until = Instant::now() + limit;
        let serial = self.send(head, body, file)?;
        loop {
            let m = self.take(Some(until))?;
            match m.kind {
                REPLY if m.reply_to == serial => return Ok(m),
                ERROR if m.reply_to == serial => return Err(m.why()),
                SIGNAL if self.heard.len() < 1000 => self.heard.push_back(m),
                _ => {}
            }
        }
    }

    /// The next message that comes.
    pub fn next(&mut self, until: Option<Instant>) -> Result<Message, Why> {
        match self.heard.pop_front() {
            Some(m) => Ok(m),
            None => self.take(until),
        }
    }

    fn take(&mut self, until: Option<Instant>) -> Result<Message, Why> {
        loop {
            if let Some(n) = Message::length(&self.data) {
                let n = n?;
                if self.data.len() >= n {
                    let rest = self.data.split_off(n);
                    return Message::read(std::mem::replace(&mut self.data, rest)).ok_or(Why::Rubbish);
                }
            }
            self.more(until)?;
        }
    }

    /// Hear of the signals that `rule` describes from now on.
    pub fn listen(&mut self, rule: &str) -> Result<(), Why> {
        let mut body = Out::default();
        body.str(rule);
        let head = Head { to: BUS, path: "/org/freedesktop/DBus", interface: BUS, member: "AddMatch", signature: "s", ..Default::default() };
        self.send(&head, &body.0, None).map(drop)
    }
}

/// A connection to the socket of this name; nothing sent to it takes longer than `limit`.
fn connect(name: &[u8], limit: Duration) -> std::io::Result<UnixStream> {
    let failed = || Err(std::io::Error::last_os_error());
    // SAFETY: a new socket of ours, closed with `sock`; the address is a name
    // that has room in it, with its length; the limit is a `timeval` of ours.
    unsafe {
        let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return failed();
        }
        let sock = UnixStream::from(OwnedFd::from_raw_fd(fd));
        sock.set_write_timeout(Some(limit.max(Duration::from_millis(1))))?;
        let mut to: libc::sockaddr_un = std::mem::zeroed();
        to.sun_family = libc::AF_UNIX as _;
        // (A file's name ends with a NUL; what begins with one is as long as it is.)
        let file = name.first() != Some(&0);
        if name.is_empty() || name.len() + file as usize > to.sun_path.len() {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        for (t, c) in to.sun_path.iter_mut().zip(name) {
            *t = *c as _;
        }
        let n = std::mem::offset_of!(libc::sockaddr_un, sun_path) + name.len() + file as usize;
        if libc::connect(fd, (&to as *const libc::sockaddr_un).cast(), n as _) != 0 {
            return failed();
        }
        Ok(sock)
    }
}

/// The beginning of `bytes`, with an open file: how much of them went.
pub fn send_with(sock: &UnixStream, bytes: &[u8], file: BorrowedFd) -> std::io::Result<usize> {
    // SAFETY: one piece of memory of ours to read, and room for the message with
    // one file's number, at the place the system's own macros say.
    unsafe {
        let mut piece = libc::iovec { iov_base: bytes.as_ptr() as *mut _, iov_len: bytes.len() };
        let mut room = [0u64; 4];
        let mut m: libc::msghdr = std::mem::zeroed();
        (m.msg_iov, m.msg_iovlen) = (&mut piece, 1);
        m.msg_control = room.as_mut_ptr().cast();
        m.msg_controllen = libc::CMSG_SPACE(4) as _;
        let c = libc::CMSG_FIRSTHDR(&m);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN(4) as _;
        libc::CMSG_DATA(c).cast::<i32>().write_unaligned(file.as_raw_fd());
        let n = libc::sendmsg(sock.as_raw_fd(), &m, libc::MSG_NOSIGNAL);
        usize::try_from(n).map_err(|_| std::io::Error::last_os_error())
    }
}

// ------------------------------------------------------------------ files' names

/// `file:///...` for a path from the root on: letters, digits and `-._~/` as they
/// are, every other byte as `%41`, so that no name is anything but a name.
pub fn uri(path: &Path) -> String {
    let mut out = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(b as char);
        } else {
            out += &format!("%{b:02X}");
        }
    }
    out
}

/// The path such a one names. (`?` and `#` are taken for what they are: whoever
/// writes them so means the file's name.)
pub fn path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file:")?;
    // (Behind two slashes stands the PC's name, or nothing.)
    let rest = rest.strip_prefix("//").map_or(Some(rest), |r| r.find('/').map(|n| &r[n..]))?;
    let name = unescaped(rest.as_bytes())?;
    (name.first() == Some(&b'/') && !name.contains(&0)).then(|| OsString::from_vec(name).into())
}
