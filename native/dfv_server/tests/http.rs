//! The reader of requests and the writer of answers (ENGINE_DESIGN 3.1 and 10).
#![cfg(target_os = "linux")]

#[path = "common/fake.rs"]
mod fake;

use std::io::{ErrorKind, Read, Seek, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dfv_jobs::service::{Code, Fault};
use dfv_server::http::{self, Bad, Body, Conn, Reply, Stream};
use fake::{read, Fake};

const POST: &str = "POST /v1/thumbnail?width=64 HTTP/1.1\r\nHost: a\r\n";

/// Its code, or none for one that is answered nothing.
fn code(bad: Bad) -> Option<Code> {
    match bad {
        Bad::Fault(Fault { code, message }) => {
            assert!(!message.is_empty());
            Some(code)
        }
        Bad::Gone(_) => None,
    }
}

#[test]
fn good_heads() {
    for piece in [1, 2, 3, 7, 4096] {
        let (head, body) = read(format!("{POST}X-Some: \t a b \t\r\nCONTENT-length: 3\r\n\r\nabcdef").as_bytes(), piece, 10).unwrap();
        assert_eq!((head.method.as_str(), head.path.as_str(), head.query.as_str()), ("POST", "/v1/thumbnail", "width=64"));
        assert_eq!((head.header("x-some"), head.header("content-length"), head.body), (Some("a b"), Some("3"), Body::Length(3)));
        assert_eq!(body, b"abc", "what stands behind the body is none of it");
        let (head, body) = read(b"GET /health HTTP/1.1\r\nHost:\r\n\r\n", piece, 0).unwrap();
        assert_eq!((head.query.as_str(), head.header("host"), head.body, body.len()), ("", Some(""), Body::None, 0));
        // (nginx speaks it to those behind it.)
        let (head, _) = read(b"GET /health? HTTP/1.0\r\n\r\n", piece, 0).unwrap();
        assert!(!head.goes_on);
        let (head, body) = read(format!("{POST}transfer-encoding: Chunked\r\n\r\n3\r\nab\n\r\n0A ; x=\"y\"\r\n0123456789\r\n0\r\nX: y\r\n\r\n").as_bytes(), piece, 13).unwrap();
        assert_eq!((head.body, body.as_slice()), (Body::Chunked, &b"ab\n0123456789"[..]));
    }
}

#[test]
fn bad_heads() {
    let long = "x".repeat(http::HEAD);
    let many = "a: b\r\n".repeat(101);
    for (head, want) in [
        // Two lengths, or what could be taken for two.
        (format!("{POST}Content-Length: 3\r\nTransfer-Encoding: chunked\r\n\r\nabc"), Code::BadRequest),
        (format!("{POST}Content-Length: 3\r\nContent-Length: 3\r\n\r\nabc"), Code::BadRequest),
        (format!("{POST}Content-Length: 3\r\ncontent-length: 4\r\n\r\nabcd"), Code::BadRequest),
        (format!("{POST}Content-Length: 3, 3\r\n\r\nabc"), Code::BadRequest),
        (format!("{POST}Content-Length: +3\r\n\r\nabc"), Code::BadRequest),
        (format!("{POST}Content-Length: -3\r\n\r\nabc"), Code::BadRequest),
        (format!("{POST}Content-Length: 0x3\r\n\r\nabc"), Code::BadRequest),
        (format!("{POST}Content-Length: 3 3\r\n\r\nabc"), Code::BadRequest),
        (format!("{POST}Content-Length:\r\n\r\nabc"), Code::BadRequest),
        (format!("{POST}Content-Length: 18446744073709551616\r\n\r\nabc"), Code::BadRequest),
        (format!("{POST}Content-Length : 3\r\n\r\nabc"), Code::BadRequest),
        (format!("{POST}Transfer-Encoding: gzip, chunked\r\n\r\n0\r\n\r\n"), Code::BadRequest),
        (format!("{POST}Transfer-Encoding: chunked, chunked\r\n\r\n0\r\n\r\n"), Code::BadRequest),
        (format!("{POST}Transfer-Encoding: identity\r\n\r\n"), Code::BadRequest),
        (format!("{POST}Transfer-Encoding: \"chunked\"\r\n\r\n0\r\n\r\n"), Code::BadRequest),
        (format!("{POST}Transfer-Encoding:\r\n\r\n"), Code::BadRequest),
        (format!("{POST}Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"), Code::BadRequest),
        ("POST / HTTP/1.0\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".into(), Code::BadRequest),
        // Lines.
        (format!("{POST}A: b\r\n c\r\n\r\n"), Code::BadRequest),
        (format!("{POST}A: b\r\n\tContent-Length: 3\r\n\r\n"), Code::BadRequest),
        (format!("{POST}A: b\n\r\n"), Code::BadRequest),
        (format!("{POST}A: b\n\n"), Code::BadRequest),
        (format!("{POST}A: b\rC: d\r\n\r\n"), Code::BadRequest),
        (format!("{POST}A: b\r\r\n\r\n"), Code::BadRequest),
        ("GET / HTTP/1.1\nHost: a\n\n".into(), Code::BadRequest),
        (format!("\r\n{POST}\r\n"), Code::BadRequest),
        (format!("{POST}no colon\r\n\r\n"), Code::BadRequest),
        (format!("{POST}: nameless\r\n\r\n"), Code::BadRequest),
        (format!("{POST}A(b): c\r\n\r\n"), Code::BadRequest),
        (format!("{POST}A: b\0c\r\n\r\n"), Code::BadRequest),
        (format!("{POST}A: b\x1bc\r\n\r\n"), Code::BadRequest),
        // Who and what.
        ("GET / HTTP/1.1\r\n\r\n".into(), Code::BadRequest),
        (format!("{POST}Host: b\r\n\r\n"), Code::BadRequest),
        (format!("{POST}Authorization: Bearer a\r\nauthorization: Bearer b\r\n\r\n"), Code::BadRequest),
        (format!("{POST}Expect: 200-ok\r\n\r\n"), Code::BadRequest),
        ("GET http://a/health HTTP/1.1\r\nHost: a\r\n\r\n".into(), Code::BadRequest),
        ("OPTIONS * HTTP/1.1\r\nHost: a\r\n\r\n".into(), Code::BadRequest),
        ("CONNECT a:80 HTTP/1.1\r\nHost: a\r\n\r\n".into(), Code::BadRequest),
        ("GET /a#b HTTP/1.1\r\nHost: a\r\n\r\n".into(), Code::BadRequest),
        ("GET /\u{e4} HTTP/1.1\r\nHost: a\r\n\r\n".into(), Code::BadRequest),
        ("GET  / HTTP/1.1\r\nHost: a\r\n\r\n".into(), Code::BadRequest),
        ("GET / x HTTP/1.1\r\nHost: a\r\n\r\n".into(), Code::BadRequest),
        ("GET /\r\n\r\n".into(), Code::BadRequest),
        ("GET / HTTP/2.0\r\nHost: a\r\n\r\n".into(), Code::BadRequest),
        ("PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".into(), Code::BadRequest),
        ("\x16\x03\x01\x02\0\x01\0\x01\u{fc}\x03\x03\r\n\r\n".into(), Code::BadRequest),
        // Too much.
        (format!("{POST}A: {long}\r\n\r\n"), Code::HeadersTooLarge),
        (format!("GET /{long} HTTP/1.1\r\nHost: a\r\n\r\n"), Code::HeadersTooLarge),
        (format!("GET /{long}"), Code::HeadersTooLarge),
        (format!("{POST}{many}\r\n"), Code::HeadersTooLarge),
    ] {
        for piece in [1, 5, usize::MAX] {
            let got = read(head.as_bytes(), piece, 1000).map_err(code);
            assert_eq!(got.as_ref().err(), Some(&Some(want)), "{:.100?}: {got:?}", head);
        }
    }
    // One that is cut off has nobody to answer, and one that stands still is told so.
    for cut in 0..POST.len() {
        assert_eq!(read(&POST.as_bytes()[..cut], 9, 0).map_err(code), Err(None), "{cut}");
        let mut slow = Fake::new(&POST.as_bytes()[..cut], 9);
        slow.stalls = true;
        assert_eq!(http::read_head(&mut slow).map_err(code), Err(Some(Code::TooSlow)), "{cut}");
    }
}

#[test]
fn bad_bodies() {
    let chunks = format!("{POST}Transfer-Encoding: chunked\r\n\r\n");
    let (long, behind) = ("x".repeat(1100), "A: b\r\n".repeat(300));
    for (body, want) in [
        ("3\r\nabcd\r\n0\r\n\r\n", Some(Code::BadRequest)),
        ("3\nabc\r\n0\r\n\r\n", Some(Code::BadRequest)),
        ("3\r\nabc\n0\r\n\r\n", Some(Code::BadRequest)),
        ("3\r\nabc0\r\n\r\n", Some(Code::BadRequest)),
        ("3\r\r\nabc\r\n0\r\n\r\n", Some(Code::BadRequest)),
        ("\r\nabc\r\n0\r\n\r\n", Some(Code::BadRequest)),
        ("0x3\r\nabc\r\n0\r\n\r\n", Some(Code::BadRequest)),
        ("+3\r\nabc\r\n0\r\n\r\n", Some(Code::BadRequest)),
        ("-3\r\nabc\r\n0\r\n\r\n", Some(Code::BadRequest)),
        ("3 3\r\nabc\r\n0\r\n\r\n", Some(Code::BadRequest)),
        ("3 \r\nabc\r\n0\r\n\r\n", Some(Code::BadRequest)),
        (" 3\r\nabc\r\n0\r\n\r\n", Some(Code::BadRequest)),
        ("; x\r\nabc\r\n0\r\n\r\n", Some(Code::BadRequest)),
        ("3;\0\r\nabc\r\n0\r\n\r\n", Some(Code::BadRequest)),
        ("00000000000000003\r\nabc\r\n0\r\n\r\n", Some(Code::BadRequest)),
        ("10000000000000000\r\nabc\r\n0\r\n\r\n", Some(Code::BadRequest)),
        (&format!("3;{long}\r\nabc\r\n0\r\n\r\n"), Some(Code::BadRequest)),
        (&format!("3;{long}"), Some(Code::BadRequest)),
        (&format!("0\r\n{behind}\r\n"), Some(Code::BadRequest)),
        ("0\r\nA: b\n\r\n", Some(Code::BadRequest)),
        ("b\r\n01234567890\r\n0\r\n\r\n", Some(Code::TooLarge)),
        ("6\r\n012345\r\n5\r\n01234\r\n0\r\n\r\n", Some(Code::TooLarge)),
        ("5\r\n01234\r\nffffffffffffffff\r\n01234", Some(Code::TooLarge)),
        // Cut off.
        ("3\r\nab", None),
        ("3\r\nabc\r\n", None),
        ("0\r\n", None),
        ("0\r\nA: b\r\n", None),
    ] {
        for piece in [1, 4, usize::MAX] {
            assert_eq!(read(format!("{chunks}{body}").as_bytes(), piece, 10).map_err(code), Err(want), "{body:.60?}");
        }
    }
    let lengths = |n: u64, body: &str| read(format!("{POST}Content-Length: {n}\r\n\r\n{body}").as_bytes(), 3, 10).map_err(code).map(|(_, body)| body.len());
    assert_eq!((lengths(10, "0123456789"), lengths(0, "")), (Ok(10), Ok(0)));
    assert_eq!((lengths(11, "01234567890"), lengths(1 << 40, "x")), (Err(Some(Code::TooLarge)), Err(Some(Code::TooLarge))));
    assert_eq!(lengths(5, "0123"), Err(None));
}

/// What a body is stopped by: no more room for it, one that can't be put down, and time.
#[test]
fn where_bodies_end() {
    let input = [vec![b'x'; 300_000], b"rest".to_vec()].concat();
    let mut asked = 0;
    let mut room = |n: u64| {
        asked += n;
        if asked > 200_000 { Err(Fault::new(Code::Busy, "full")) } else { Ok(()) }
    };
    let mut to = Vec::new();
    let got = http::read_body(&mut Fake::new(&input, 50_000), Body::Length(300_000), &mut to, 1 << 20, &mut room);
    assert_eq!((got.map_err(code), to.len()), (Err(Some(Code::Busy)), 200_000), "nothing is written that there is no room for");
    let mut full = std::fs::OpenOptions::new().write(true).open("/dev/full").unwrap();
    let got = http::read_body(&mut Fake::new(&input, 50_000), Body::Length(300_000), &mut full, 1 << 20, &mut |_| Ok(()));
    assert_eq!(got.map_err(code), Err(Some(Code::NoMemory)));
    let mut slow = Fake::new(&input[..1000], 300);
    slow.stalls = true;
    let got = http::read_body(&mut slow, Body::Length(300_000), &mut Vec::new(), 1 << 20, &mut |_| Ok(()));
    assert_eq!(got.map_err(code), Err(Some(Code::TooSlow)));
}

/// A body and an answer in small parts: more time comes with each 64 KB, not with each part.
#[test]
fn time_for_so_many_bytes() {
    let mut s = Fake::new(&vec![1; 300_000], 1000);
    http::read_body(&mut s, Body::Length(300_000), &mut Vec::new(), 1 << 20, &mut |_| Ok(())).unwrap();
    assert!((1..=5).contains(&s.later.get()), "{}", s.later.get());
    let mut s = Fake::new(b"", 1000);
    http::answer(&mut s, 200, &[], Reply::Bytes(&vec![1; 300_000])).unwrap();
    assert!((1..=5).contains(&s.later.get()), "{}", s.later.get());
}

#[test]
fn a_client_that_asks_first() {
    let asks = |head: &str| {
        let mut s = Fake::new(head.as_bytes(), usize::MAX);
        let head = http::read_head(&mut s).unwrap();
        http::go_on(&mut s, &head).unwrap();
        String::from_utf8(s.sent).unwrap()
    };
    assert_eq!(asks(&format!("{POST}Expect: 100-Continue\r\nContent-Length: 3\r\n\r\n")), "HTTP/1.1 100 Continue\r\n\r\n");
    assert_eq!(asks(&format!("{POST}Content-Length: 3\r\n\r\n")), "");
    assert_eq!(asks(&format!("{POST}Expect: 100-continue\r\n\r\n")), "", "nothing is to come");
    assert_eq!(asks("POST / HTTP/1.0\r\nExpect: 100-continue\r\nContent-Length: 3\r\n\r\n"), "", "it wouldn't know what that is");
}

#[test]
fn answers() {
    let mut s = Fake::new(b"", 7);
    http::answer(&mut s, 200, &[("Content-Type", "text/plain"), ("DFV-Note", "a\r\nSet-Cookie: x\u{e4}\0")], Reply::Bytes(b"hello")).unwrap();
    let told = String::from_utf8(s.sent).unwrap();
    let (head, body) = told.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nDFV-Note: a??Set-Cookie: x??\r\nContent-Length: 5\r\n"), "{head}");
    assert!(head.ends_with("\r\nConnection: close"));
    assert_eq!(body, "hello");

    let bytes: Vec<u8> = (0..400_000u32).map(|i| (i % 251) as u8).collect();
    let mut file = tempfile();
    file.write_all(&bytes).unwrap();
    for length in [0, 1, 100_000, 131_072, 400_000] {
        file.rewind().unwrap();
        let mut s = Fake::new(b"", 100_000);
        http::answer(&mut s, 200, &[], Reply::File(&file, length)).unwrap();
        let at = s.sent.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        assert!(String::from_utf8_lossy(&s.sent[..at]).contains(&format!("\r\nContent-Length: {length}\r\n")));
        assert!(s.sent[at..] == bytes[..length as usize], "{length}");
    }
    // A file that is shorter than it was: no whole answer, and the client sees that.
    file.rewind().unwrap();
    assert_eq!(http::answer(&mut Fake::new(b"", 1 << 20), 200, &[], Reply::File(&file, 400_001)).unwrap_err().kind(), ErrorKind::UnexpectedEof);
}

fn tempfile() -> std::fs::File {
    let path = std::env::temp_dir().join(format!("dfv-http-{}", std::process::id()));
    let file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    file
}

fn tcp() -> (Conn<TcpStream>, TcpStream) {
    let door = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = TcpStream::connect(door.local_addr().unwrap()).unwrap();
    (Conn::new(door.accept().unwrap().0).unwrap(), client)
}

/// Real sockets: what waits ends when it is told to, and a client that is there is told
/// from one that isn't.
#[test]
fn over_sockets() {
    let (mut s, mut client) = tcp();
    client.write_all(format!("{POST}Content-Length: 5\r\n\r\nab").as_bytes()).unwrap();
    let head = http::read_head(&mut s).unwrap();
    let mut buf = [0; 10];
    assert_eq!((head.body, s.read(&mut buf).unwrap()), (Body::Length(5), 2), "what was read too early is there again");
    let t = Instant::now();
    s.deadline(t + Duration::from_millis(80)).unwrap();
    assert_eq!(s.read(&mut buf).unwrap_err().kind(), ErrorKind::TimedOut);
    assert!((80..1000).contains(&t.elapsed().as_millis()), "{:?}", t.elapsed());
    // One that takes nothing.
    s.deadline(Instant::now() + Duration::from_millis(80)).unwrap();
    let much = vec![0; 64 << 20];
    assert_eq!(s.write_all(&much).unwrap_err().kind(), ErrorKind::TimedOut);

    // Nothing more to say, and still there: with a word from us as well.
    let (mut s, mut client) = tcp();
    assert!(!http::silent(s.as_fd()) && !http::gone(s.as_fd()));
    client.shutdown(std::net::Shutdown::Write).unwrap();
    wait(|| http::silent(s.as_fd()));
    http::nudge(s.as_fd());
    std::thread::sleep(Duration::from_millis(50));
    assert!(!http::gone(s.as_fd()));
    http::answer(&mut s, 200, &[], Reply::Bytes(b"x")).unwrap();
    s.no_more().unwrap();
    let mut told = String::new();
    client.read_to_string(&mut told).unwrap();
    assert!(told.starts_with("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\n") && told.ends_with("\r\n\r\nx"), "{told}");

    // One that has closed.
    let (s, client) = tcp();
    drop(client);
    wait(|| http::silent(s.as_fd()));
    http::nudge(s.as_fd());
    wait(|| http::gone(s.as_fd()));
    let (ours, theirs) = UnixStream::pair().unwrap();
    let s = Conn::new(ours).unwrap();
    assert!(!http::gone(s.as_fd()));
    theirs.shutdown(std::net::Shutdown::Write).unwrap();
    assert!(http::silent(s.as_fd()) && !http::gone(s.as_fd()));
    drop(theirs);
    assert!(http::gone(s.as_fd()));
}

fn wait(mut done: impl FnMut() -> bool) {
    let t = Instant::now();
    while !done() {
        assert!(t.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// An answer that comes before the whole request gets there, while the client still sends.
#[test]
fn refused_early() {
    let (mut s, mut client) = tcp();
    let sends = std::thread::spawn(move || {
        client.write_all(format!("{POST}Content-Length: 30000000\r\n\r\n").as_bytes()).unwrap();
        let _ = client.write_all(&vec![1; 30_000_000]);
        let mut told = String::new();
        client.read_to_string(&mut told).map(|_| told)
    });
    http::read_head(&mut s).unwrap();
    http::answer(&mut s, 413, &[], Reply::Bytes(b"{}")).unwrap();
    http::drop_rest(&mut s);
    drop(s);
    assert!(sends.join().unwrap().unwrap().starts_with("HTTP/1.1 413 Content Too Large\r\n"));
}

/// Requests changed here and there, a million of them, the same in every run: nothing
/// panics, and what is read doesn't hang on the pieces it comes in.
#[test]
fn a_million_mutations() {
    let seeds: Vec<Vec<u8>> = [
        format!("{POST}Content-Length: 11\r\n\r\nhello world"),
        format!("{POST}Transfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6;a=b\r\n world\r\n0\r\nA: b\r\n\r\n"),
        format!("{POST}Expect: 100-continue\r\nAuthorization: Bearer abc\r\nAccept: */*\r\nContent-Length: 2\r\n\r\nhi"),
        "GET /v1/status?x=1&y=%20 HTTP/1.1\r\nHost: localhost:8790\r\nUser-Agent: curl/8.5.0\r\n\r\n".into(),
        "GET /health HTTP/1.0\r\n\r\n".into(),
    ]
    .map(String::into_bytes)
    .into();
    const WORDS: [&[u8]; 16] =
        [b"\r\n", b"\n", b"\r", b"\r\n\r\n", b" ", b"\t", b":", b"0", b"ffffffffffffffff", b"Content-Length: 5\r\n", b"Transfer-Encoding: chunked\r\n", b"Host: b\r\n", b"\0", b"\xff", b";", b","];
    let (threads, good) = (4, AtomicUsize::new(0));
    std::thread::scope(|scope| {
        for thread in 0..threads {
            let (seeds, good) = (&seeds, &good);
            scope.spawn(move || {
                let mut x = 0x9E3779B97F4A7C15u64 ^ (thread + 1);
                let mut next = move |below: usize| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    (x >> 20) as usize % below
                };
                for _ in 0..1_000_000 / threads {
                    let mut input = seeds[next(seeds.len())].clone();
                    for _ in 0..=next(4) {
                        let at = next(input.len() + 1);
                        match next(5) {
                            0 if at < input.len() => input[at] = next(256) as u8,
                            1 if at < input.len() => input[at] ^= 1 << next(8),
                            2 => drop(input.splice(at..at, WORDS[next(WORDS.len())].iter().copied())),
                            3 => drop(input.drain(at..(at + next(12)).min(input.len()))),
                            _ => {
                                let part = input[at..(at + next(40)).min(input.len())].to_vec();
                                let to = next(input.len() + 1);
                                input.splice(to..to, part);
                            }
                        }
                    }
                    if fake::holds(&input, next(40) + 1) {
                        good.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    // (Else only the first line would have been tried.)
    let good = good.into_inner();
    assert!((100_000..900_000).contains(&good), "{good} were good");
}
