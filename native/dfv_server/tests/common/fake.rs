//! A connection that is none: what the client sends, in pieces, and what it is sent.
//! (For the tests, and for fuzz/.)
#![allow(dead_code)]

use std::cell::Cell;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::time::Instant;

use dfv_server::http::{self, Bad, Body, Head, Stream};

pub struct Fake {
    input: Vec<u8>,
    at: usize,
    /// The most that one `read` gives.
    piece: usize,
    /// Behind `input` nothing comes, and it doesn't end either.
    pub stalls: bool,
    pub sent: Vec<u8>,
    /// How much of `input` had been read when `sent` began.
    pub sent_at: Option<usize>,
    pub ended: Cell<bool>,
    /// How often it was given more time.
    pub later: Cell<usize>,
    until: Cell<Option<Instant>>,
    fd: File,
}

impl Fake {
    pub fn new(input: &[u8], piece: usize) -> Fake {
        let fd = File::open("/dev/null").unwrap();
        Fake { input: input.into(), at: 0, piece: piece.max(1), stalls: false, sent: Vec::new(), sent_at: None, ended: Cell::new(false), later: Cell::new(0), until: Cell::new(None), fd }
    }
}

impl Read for Fake {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(self.piece).min(self.input.len() - self.at);
        if n == 0 && self.stalls {
            return Err(ErrorKind::TimedOut.into());
        }
        buf[..n].copy_from_slice(&self.input[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

impl Write for Fake {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.sent_at.get_or_insert(self.at);
        let n = buf.len().min(self.piece);
        self.sent.extend_from_slice(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl AsFd for Fake {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

impl Stream for Fake {
    fn deadline(&self, at: Instant) -> io::Result<()> {
        if self.until.replace(Some(at)).is_some_and(|old| old < at) {
            self.later.set(self.later.get() + 1);
        }
        Ok(())
    }

    fn no_more(&self) -> io::Result<()> {
        self.ended.set(true);
        Ok(())
    }

    fn unread(&mut self, bytes: &[u8]) {
        self.at -= bytes.len();
        assert_eq!(&self.input[self.at..self.at + bytes.len()], bytes, "other bytes than were read");
    }
}

/// A request read as a whole: its head and its body.
pub fn read(input: &[u8], piece: usize, most: u64) -> Result<(Head, Vec<u8>), Bad> {
    let mut s = Fake::new(input, piece);
    let head = http::read_head(&mut s)?;
    let mut body = Vec::new();
    http::go_on(&mut s, &head)?;
    let n = http::read_body(&mut s, head.body, &mut body, most, &mut |_| Ok(()))?;
    assert_eq!(n, body.len() as u64);
    Ok((head, body))
}

/// What holds for any bytes at all, as `input`. True if it is a request.
pub fn holds(input: &[u8], piece: usize) -> bool {
    const MOST: u64 = 5000;
    let (whole, parts) = (read(input, usize::MAX, MOST), read(input, piece, MOST));
    match (whole, parts) {
        (Ok(whole), Ok(parts)) => {
            assert_eq!(whole, parts, "read in pieces it is another request");
            let (head, body) = whole;
            assert!(body.len() as u64 <= MOST);
            assert!(head.path.starts_with('/') && !head.path.contains('?'));
            let has = |name| head.headers.iter().filter(|(n, _)| n == name).count();
            assert!(has("content-length") + has("transfer-encoding") <= 1);
            assert!(head.headers.iter().all(|(name, value)| !name.contains([' ', ':', '\r', '\n']) && !value.contains(['\r', '\n', '\0'])));
            assert_eq!(head.body == Body::None, has("content-length") + has("transfer-encoding") == 0);
            if let Body::Length(n) = head.body {
                assert_eq!(n, body.len() as u64);
            }
            true
        }
        (Err(_), Err(_)) => false,
        (whole, parts) => panic!("whole: {whole:?}\nin pieces: {parts:?}"),
    }
}
