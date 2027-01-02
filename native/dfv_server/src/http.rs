//! HTTP/1.1, one request for each connection (ENGINE_DESIGN 3.1): the head is read
//! strictly, by `httparse` and rules of our own. What two programs could read in two ways
//! is refused.

use std::cell::Cell;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::time::{Duration, Instant};

use dfv_jobs::service::{Code, Fault};

/// Bytes of a head, and how long it may take to come.
pub const HEAD: usize = 16 << 10;
pub const HEAD_TIME: Duration = Duration::from_secs(10);
/// Of a body, and of an answer, so many bytes (or the rest) have to get through in this
/// time, again and again; and all of it in that.
pub const STEP: usize = 64 << 10;
pub const STALLED: Duration = Duration::from_secs(30);
pub const BODY_TIME: Duration = Duration::from_secs(600);
/// For how long what nobody wants any more is still taken.
const DROPPED: Duration = Duration::from_secs(2);
/// Bytes of a line between two parts of a body, and of all those behind the last.
const CHUNK_LINE: usize = 1 << 10;

const GO_ON: &[u8] = b"HTTP/1.1 100 Continue\r\n\r\n";

/// Until when the next bytes have to get through.
struct Pace {
    /// The next `STEP`, of which so many are through; and all.
    step: Instant,
    through: usize,
    all: Instant,
}

impl Pace {
    fn new() -> Pace {
        let now = Instant::now();
        Pace { step: now + STALLED, through: 0, all: now + BODY_TIME }
    }

    fn until(&self) -> Instant {
        self.step.min(self.all)
    }

    fn passed(&mut self, bytes: usize) {
        self.through += bytes;
        if self.through >= STEP {
            (self.step, self.through) = (Instant::now() + STALLED, 0);
        }
    }
}

/// A connection, over TCP or a socket of this machine.
pub trait Stream: Read + Write + AsFd {
    /// What is read and written from now on is to be done by then (else `TimedOut`).
    fn deadline(&self, at: Instant) -> io::Result<()>;
    /// Nothing more is sent: the other side has the end of the answer.
    fn no_more(&self) -> io::Result<()>;
    /// These were read too early: they come again with the next `read`.
    fn unread(&mut self, bytes: &[u8]);
}

/// `Stream` over a socket.
pub struct Conn<S> {
    socket: S,
    until: Cell<Instant>,
    back: Vec<u8>,
}

impl<S: Read + Write + AsFd> Conn<S> {
    pub fn new(socket: S) -> io::Result<Conn<S>> {
        let fd = socket.as_fd().as_raw_fd();
        // SAFETY: `fd` is open for as long as `socket` is there.
        let set = unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            flags >= 0 && libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) >= 0
        };
        if !set {
            return Err(io::Error::last_os_error());
        }
        Ok(Conn { socket, until: Cell::new(Instant::now() + HEAD_TIME), back: Vec::new() })
    }

    /// `act` until it didn't have to wait.
    fn when_ready<T>(&mut self, events: i16, mut act: impl FnMut(&mut S) -> io::Result<T>) -> io::Result<T> {
        loop {
            match act(&mut self.socket) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                done => return done,
            }
            let left = self.until.get().saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ErrorKind::TimedOut.into());
            }
            poll(self.socket.as_fd(), events, left);
        }
    }
}

/// What there is of `events` (and of `POLLERR`, `POLLHUP`) after `wait` at the most.
fn poll(fd: BorrowedFd, events: i16, wait: Duration) -> i16 {
    let mut one = libc::pollfd { fd: fd.as_raw_fd(), events, revents: 0 };
    // (Rounded up: else the last millisecond is spent in circles.)
    let ms = wait.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32;
    // SAFETY: one live pollfd.
    unsafe { libc::poll(&mut one, 1, ms) };
    one.revents
}

impl<S: Read + Write + AsFd> Read for Conn<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.back.is_empty() {
            let n = buf.len().min(self.back.len());
            buf[..n].copy_from_slice(&self.back[..n]);
            self.back.drain(..n);
            return Ok(n);
        }
        self.when_ready(libc::POLLIN, |s| s.read(buf))
    }
}

impl<S: Read + Write + AsFd> Write for Conn<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.when_ready(libc::POLLOUT, |s| s.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<S: AsFd> AsFd for Conn<S> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.socket.as_fd()
    }
}

impl<S: Read + Write + AsFd> Stream for Conn<S> {
    fn deadline(&self, at: Instant) -> io::Result<()> {
        self.until.set(at);
        Ok(())
    }

    fn no_more(&self) -> io::Result<()> {
        // SAFETY: the socket is open.
        match unsafe { libc::shutdown(self.socket.as_fd().as_raw_fd(), libc::SHUT_WR) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn unread(&mut self, bytes: &[u8]) {
        self.back.splice(..0, bytes.iter().copied());
    }
}

/// Whether nobody is there any more for the answer. Not one that only has nothing more to
/// say (`shutdown`): over TCP one that has closed looks the same until something is sent
/// to it, which is what `nudge` is for.
pub fn gone(client: BorrowedFd) -> bool {
    poll(client, 0, Duration::ZERO) & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
}

/// Whether the client will say nothing more.
pub fn silent(client: BorrowedFd) -> bool {
    poll(client, libc::POLLRDHUP, Duration::ZERO) & libc::POLLRDHUP != 0
}

/// Send a client that is `silent` something that means nothing ("100 Continue", of which
/// there may be any number before an answer): if it has closed, `gone` says so soon after.
/// Only where nothing of the answer has been sent, and only to HTTP/1.1 (`Head::goes_on`).
pub fn nudge(client: BorrowedFd) {
    // SAFETY: a live buffer of that length, and an open socket.
    unsafe { libc::send(client.as_raw_fd(), GO_ON.as_ptr().cast(), GO_ON.len(), libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) };
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    pub method: String,
    pub path: String,
    /// Behind the "?", as it came.
    pub query: String,
    /// Names in small letters.
    pub headers: Vec<(String, String)>,
    pub body: Body,
    /// It is HTTP/1.1, whose clients know "100 Continue".
    pub goes_on: bool,
}

impl Head {
    /// The first header `name` (small letters).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, value)| value.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Body {
    None,
    Length(u64),
    Chunked,
}

/// What is sent behind the head.
#[derive(Debug)]
pub enum Reply<'a> {
    Bytes(&'a [u8]),
    /// So many bytes of it.
    File(&'a File, u64),
}

/// Why there is no request.
#[derive(Debug)]
pub enum Bad {
    /// It is answered with this.
    Fault(Fault),
    /// There is nobody to answer.
    Gone(io::Error),
}

impl From<Fault> for Bad {
    fn from(fault: Fault) -> Bad {
        Bad::Fault(fault)
    }
}

fn bad(why: &str) -> Bad {
    Bad::Fault(Fault::new(Code::BadRequest, why))
}

/// Read some of it: never nothing.
fn some(s: &mut dyn Stream, buf: &mut [u8], what: &str) -> Result<usize, Bad> {
    match s.read(buf) {
        Ok(0) => Err(Bad::Gone(ErrorKind::UnexpectedEof.into())),
        Ok(n) => Ok(n),
        Err(e) if e.kind() == ErrorKind::TimedOut => Err(Fault::new(Code::TooSlow, format!("{what} took too long to come")).into()),
        Err(e) => Err(Bad::Gone(e)),
    }
}

/// Whether each line of `bytes` ends with both CR and LF, and neither stands alone. (The
/// last byte may be a CR whose LF is still to come.)
fn whole_lines(bytes: &[u8]) -> bool {
    bytes.iter().enumerate().all(|(i, b)| match b {
        b'\n' => i > 0 && bytes[i - 1] == b'\r',
        b'\r' => bytes.get(i + 1).is_none_or(|next| *next == b'\n'),
        _ => true,
    })
}

pub fn read_head(s: &mut dyn Stream) -> Result<Head, Bad> {
    s.deadline(Instant::now() + HEAD_TIME).map_err(Bad::Gone)?;
    let mut got = Vec::with_capacity(2048);
    let mut part = [0u8; 4096];
    let end = loop {
        let n = some(s, &mut part, "the head of the request")?;
        let from = got.len().saturating_sub(3);
        got.extend_from_slice(&part[..n]);
        let end = got[from..].windows(4).position(|w| w == b"\r\n\r\n").map(|at| from + at + 4);
        if !whole_lines(&got[..end.unwrap_or(got.len()).min(HEAD)]) {
            return Err(bad("a line of the head doesn't end with CR and LF"));
        }
        if end.unwrap_or(got.len()) > HEAD {
            return Err(Fault::new(Code::HeadersTooLarge, format!("the head of the request is larger than {} KB", HEAD >> 10)).into());
        }
        if let Some(end) = end {
            break end;
        }
    };
    let head = parse(&got[..end])?;
    s.unread(&got[end..]);
    Ok(head)
}

/// The head `bytes`, whole and with the empty line behind it.
fn parse(bytes: &[u8]) -> Result<Head, Bad> {
    // (`httparse` passes over empty lines before it.)
    if bytes.starts_with(b"\r\n") {
        return Err(bad("an empty line before the request"));
    }
    let mut room = [httparse::EMPTY_HEADER; 100];
    let mut request = httparse::Request::new(&mut room);
    match request.parse(bytes) {
        Ok(httparse::Status::Complete(n)) if n == bytes.len() => {}
        Err(httparse::Error::TooManyHeaders) => return Err(Fault::new(Code::HeadersTooLarge, "more than 100 headers").into()),
        Err(e) => return Err(bad(&format!("this is no HTTP request: {e}"))),
        Ok(_) => return Err(bad("this is no HTTP request")),
    }
    let (Some(method), Some(target), Some(version)) = (request.method, request.path, request.version) else {
        return Err(bad("this is no HTTP request"));
    };
    if !target.starts_with('/') || !target.bytes().all(|b| b.is_ascii_graphic() && b != b'#') {
        return Err(bad("the address must begin with \"/\" and be percent-encoded"));
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let headers: Vec<(String, String)> =
        request.headers.iter().map(|h| (h.name.to_ascii_lowercase(), String::from_utf8_lossy(h.value).trim_matches([' ', '\t']).into())).collect();
    // Those whose meaning would hang on which of two is taken.
    for name in ["host", "content-length", "transfer-encoding", "expect", "authorization", "api-key", "origin", "content-type"] {
        if headers.iter().filter(|(n, _)| n == name).count() > 1 {
            return Err(bad(&format!("more than one header \"{name}\"")));
        }
    }
    let mut head = Head { method: method.into(), path: path.into(), query: query.into(), headers, body: Body::None, goes_on: version == 1 };
    if head.goes_on && head.header("host").is_none() {
        return Err(bad("no header \"host\""));
    }
    head.body = match (head.header("content-length"), head.header("transfer-encoding")) {
        (None, None) => Body::None,
        (Some(_), Some(_)) => return Err(bad("both \"content-length\" and \"transfer-encoding\"")),
        (Some(length), None) => {
            let digits = !length.is_empty() && length.bytes().all(|b| b.is_ascii_digit());
            Body::Length(length.parse().ok().filter(|_| digits).ok_or_else(|| bad("\"content-length\" is no number"))?)
        }
        (None, Some(coding)) if coding.eq_ignore_ascii_case("chunked") && head.goes_on => Body::Chunked,
        (None, Some(_)) => return Err(bad("the only \"transfer-encoding\" there is here is \"chunked\", in HTTP/1.1")),
    };
    if head.header("expect").is_some_and(|what| !what.eq_ignore_ascii_case("100-continue")) {
        return Err(bad("the only \"expect\" there is here is \"100-continue\""));
    }
    Ok(head)
}

/// The body is wanted: tell a client that waits for that.
pub fn go_on(s: &mut dyn Stream, head: &Head) -> Result<(), Bad> {
    if head.goes_on && head.body != Body::None && head.header("expect").is_some() {
        s.deadline(Instant::now() + STALLED).and_then(|()| s.write_all(GO_ON)).map_err(Bad::Gone)?;
    }
    Ok(())
}

/// The body into `to`, `most` bytes of it: how many there were. Before a part of it is
/// written, `room` is asked whether there is any for so many bytes.
pub fn read_body(s: &mut dyn Stream, body: Body, to: &mut dyn Write, most: u64, room: &mut dyn FnMut(u64) -> Result<(), Fault>) -> Result<u64, Bad> {
    let too_large = || Bad::Fault(Fault::new(Code::TooLarge, format!("more than the {most} bytes that are taken here")));
    let mut put = |part: &[u8]| -> Result<(), Bad> {
        room(part.len() as u64)?;
        to.write_all(part).map_err(|e| Fault::new(Code::NoMemory, format!("the file couldn't be put down: {e}")).into())
    };
    let mut from = Parts { s, buf: vec![0; 128 << 10], at: 0, end: 0, pace: Pace::new() };
    match body {
        Body::None => Ok(0),
        Body::Length(length) if length > most => Err(too_large()),
        Body::Length(length) => {
            from.pass(length, &mut put)?;
            Ok(length)
        }
        Body::Chunked => {
            let mut all = 0u64;
            loop {
                let size = chunk_size(from.line()?).ok_or_else(|| bad("the length of a part of the body is no number"))?;
                if size == 0 {
                    break;
                }
                all = all.checked_add(size).filter(|all| *all <= most).ok_or_else(too_large)?;
                from.pass(size, &mut put)?;
                if !from.line()?.is_empty() {
                    return Err(bad("a part of the body is longer than it says"));
                }
            }
            // Headers may come behind it, which say nothing here.
            let mut left = CHUNK_LINE;
            loop {
                let line = from.line()?.len();
                if line == 0 {
                    return Ok(all);
                }
                left = left.checked_sub(line).ok_or_else(|| bad("too much behind the body"))?;
            }
        }
    }
}

/// What stands before a part of a body: its length, in hexadecimal; then, behind a ";",
/// what says nothing here.
fn chunk_size(line: &[u8]) -> Option<u64> {
    let (size, more) = match line.iter().position(|b| !b.is_ascii_hexdigit()) {
        Some(at) => line.split_at(at),
        None => (line, &b""[..]),
    };
    let more = more.trim_ascii_start();
    let plain = more.is_empty() && size.len() == line.len() || more.starts_with(b";") && more.iter().all(|b| matches!(b, b'\t' | b' '..=b'~'));
    // (16 digits are 64 bits. None at all is no number either.)
    (plain && size.len() <= 16).then(|| u64::from_str_radix(std::str::from_utf8(size).ok()?, 16).ok())?
}

/// A body as it comes.
struct Parts<'a> {
    s: &'a mut dyn Stream,
    buf: Vec<u8>,
    /// What of `buf` hasn't been used.
    at: usize,
    end: usize,
    pace: Pace,
}

impl Parts<'_> {
    /// More into `buf`, behind what is there.
    fn more(&mut self) -> Result<(), Bad> {
        if self.at > 0 {
            self.buf.copy_within(self.at..self.end, 0);
            (self.at, self.end) = (0, self.end - self.at);
        }
        self.s.deadline(self.pace.until()).map_err(Bad::Gone)?;
        let n = some(self.s, &mut self.buf[self.end..], "the body of the request")?;
        self.pace.passed(n);
        self.end += n;
        Ok(())
    }

    /// The next `length` bytes to `put`.
    fn pass(&mut self, mut length: u64, put: &mut dyn FnMut(&[u8]) -> Result<(), Bad>) -> Result<(), Bad> {
        while length > 0 {
            if self.at == self.end {
                self.more()?;
            }
            let n = length.min((self.end - self.at) as u64) as usize;
            put(&self.buf[self.at..self.at + n])?;
            self.at += n;
            length -= n as u64;
        }
        Ok(())
    }

    /// The next line, without its end.
    fn line(&mut self) -> Result<&[u8], Bad> {
        loop {
            let there = &self.buf[self.at..self.end];
            let end = there.iter().position(|b| *b == b'\n');
            if end.unwrap_or(there.len()) > CHUNK_LINE {
                return Err(bad("a line in the body is too long"));
            }
            if let Some(end) = end {
                let from = self.at;
                self.at += end + 1;
                let line = &self.buf[from..from + end];
                return line.strip_suffix(b"\r").filter(|line| !line.contains(&b'\r')).ok_or_else(|| bad("a line in the body doesn't end with CR and LF"));
            }
            self.more()?;
        }
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        408 => "Request Timeout",
        411 => "Length Required",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        422 => "Unprocessable Content",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        507 => "Insufficient Storage",
        _ => "Error",
    }
}

/// Send the whole answer. `headers`: those besides its length and what is the same of all.
pub fn answer(s: &mut dyn Stream, status: u16, headers: &[(&str, &str)], body: Reply) -> io::Result<()> {
    let length = match body {
        Reply::Bytes(bytes) => bytes.len() as u64,
        Reply::File(_, length) => length,
    };
    let mut head = format!("HTTP/1.1 {status} {}\r\n", reason(status));
    for (name, value) in headers {
        // (One line of plain letters, whatever a worker says.)
        let value: String = value.chars().map(|c| if matches!(c, ' '..='~') { c } else { '?' }).collect();
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!("Content-Length: {length}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n"));
    let mut head = head.into_bytes();
    let mut pace = Pace::new();
    match body {
        Reply::Bytes(bytes) => {
            head.extend_from_slice(bytes);
            send(s, &head, &mut pace)
        }
        Reply::File(mut file, length) => {
            // (The first part goes with the head, in one packet where it fits.)
            let (mut buf, mut left) = (vec![0; 128 << 10], length);
            buf[..head.len()].copy_from_slice(&head);
            let mut there = head.len();
            loop {
                let most = left.min((buf.len() - there) as u64) as usize;
                file.read_exact(&mut buf[there..there + most])?;
                send(s, &buf[..there + most], &mut pace)?;
                left -= most as u64;
                there = 0;
                if left == 0 {
                    return Ok(());
                }
            }
        }
    }
}

/// All of `bytes`, to a client that takes them fast enough.
fn send(s: &mut dyn Stream, mut bytes: &[u8], pace: &mut Pace) -> io::Result<()> {
    while !bytes.is_empty() {
        s.deadline(pace.until())?;
        match s.write(bytes)? {
            0 => return Err(ErrorKind::WriteZero.into()),
            n => {
                pace.passed(n);
                bytes = &bytes[n..];
            }
        }
    }
    Ok(())
}

/// Behind an answer that came before the whole request: take what is still coming for a
/// while. (A socket closed on bytes that nobody read takes the answer with it.)
pub fn drop_rest(s: &mut dyn Stream) {
    let mut buf = [0; 16 << 10];
    if s.no_more().and_then(|()| s.deadline(Instant::now() + DROPPED)).is_ok() {
        while matches!(s.read(&mut buf), Ok(n) if n > 0) {}
    }
}
