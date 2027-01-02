//! The whole server with real workers (ENGINE_DESIGN 3 and 4): what is answered, what is
//! refused, who waits, and how it ends.
#![cfg(target_os = "linux")]

#[path = "common/server.rs"]
mod server;

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use server::{command, end, folder, picture, until, Answer, Server, TOKEN};

/// More work than is done within a second or two.
const SLOW: &str = "/v1/convert?format=avif&lossless=true";

#[test]
fn what_is_answered() {
    let s = Server::start(&[]);
    let health = end({
        let mut s = s.connect();
        s.write_all(b"GET /health HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
        s
    });
    assert_eq!((health.status, health.text()), (200, "{\"status\":\"ok\",\"version\":\"1.0.0\"}"));
    let status = s.get("/v1/status");
    let text = status.text();
    for part in ["\"version\":\"1.0.0\"", "\"sandbox\":\"full\"", "\"working\":0", "\"waiting\":0", "\"done\":0", "\"failed\":0", "\"max_body\":268435456", "\"max_pixels\":1000000000"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    let formats = s.get("/v1/formats");
    assert!(formats.status == 200 && formats.text().starts_with("{\"form\":1,\"system\":\"linux\",\"kinds\":["), "{}", formats.text());
    assert!(formats.text().contains("\"kind\":\"pam\"") && !formats.text().contains("\"format\":\"pam\""), "it is read, and not written here");
    // (Imaginary's clients send their key to every address.)
    for (path, status) in [("/health?", 200), ("/health?key=a%20b", 200), ("/health?key=", 200), ("/health?x=1", 400), ("/health?key=a&x=1", 400)] {
        assert_eq!(s.get(path).status, status, "{path}");
    }

    let ppm = picture(300, 200);
    let small = s.post("/v1/thumbnail?width=60&height=60&name=a%20b.ppm", &ppm);
    assert_eq!((small.status, small.size(), small.header("content-type"), small.header("dfv-pages")), (200, (60, 40), Some("image/jpeg"), Some("1")), "{}", small.text_or_head());
    assert!(small.body.starts_with(b"\xff\xd8\xff"));
    let timing = small.header("server-timing").unwrap();
    assert!(["queue;dur=", "look;dur=", "work;dur="].iter().all(|part| timing.contains(part)), "{timing}");
    assert!(small.header("dfv-request").unwrap().parse::<u64>().unwrap() > 0);
    let png = s.post("/v1/convert?format=png&width=100&height=100&fit=cover", &small.body);
    assert_eq!((png.status, png.header("content-type")), (200, Some("image/png")));
    let info = s.post("/v1/info", &small.body);
    assert_eq!((info.status, info.header("content-type"), info.header("image-width")), (200, Some("application/json"), None));
    assert!(info.text().starts_with("{\"type\":\"picture\"") && !info.text().contains("in.") && !info.text().contains("/var/tmp"), "{}", info.text());

    // The same in chunks, and after "100 Continue".
    let mut chunks = Vec::new();
    for part in ppm.chunks(70_001) {
        chunks.extend(format!("{:x}\r\n", part.len()).into_bytes());
        chunks.extend(part);
        chunks.extend(b"\r\n");
    }
    chunks.extend(b"0\r\n\r\n");
    let again = end(s.begin("POST /v1/thumbnail?width=60&height=60", "Transfer-Encoding: chunked\r\n", &chunks));
    assert!(again.body == small.body);
    let mut asks = s.begin("POST /v1/thumbnail?width=60", &format!("Expect: 100-continue\r\nContent-Length: {}\r\n", ppm.len()), b"");
    let mut told = [0; 25];
    asks.read_exact(&mut told).unwrap();
    assert_eq!(&told, b"HTTP/1.1 100 Continue\r\n\r\n");
    asks.write_all(&ppm).unwrap();
    // (One that has nothing more to say is still there.)
    asks.shutdown(Shutdown::Write).unwrap();
    assert!(end(asks).body == small.body);

    assert_eq!((s.status("done"), s.status("failed")), (5, 0));
    until("it is cleaned up", || s.is_clean());
    let log = s.log();
    assert!(log.contains(" /v1/thumbnail image/jpeg 180015 B in, ") && !log.contains("a%20b") && !log.contains("width") && !log.contains(TOKEN), "{log}");
}

#[test]
fn what_is_refused() {
    let s = Server::start(&["--max-body", "1M", "--max-pixels", "1M", "--max-out-pixels", "500K".replace('K', "000").as_str()]);
    let ppm = picture(40, 30);
    let length = format!("Content-Length: {}\r\n", ppm.len());
    let raw = |text: &str| {
        let mut c = s.connect();
        c.write_all(text.as_bytes()).unwrap();
        end(c)
    };
    for auth in ["", "Authorization: Bearer nonsense\r\n", "Authorization: Basic abc\r\n", "Authorization: a-token-for-the-tests\r\n", "API-Key: a-token-for-the-tests\r\n"] {
        let refused = raw(&format!("GET /v1/status HTTP/1.1\r\nHost: a\r\n{auth}\r\n"));
        assert_eq!((refused.status, refused.code().as_str(), refused.header("www-authenticate")), (401, "unauthorized", Some("Bearer")), "{auth}");
    }
    assert_eq!(raw("GET /health HTTP/1.1\r\nHost: a\r\nOrigin: http://a\r\n\r\n").code(), "forbidden");
    assert_eq!(raw("GET /health HTTP/1.1\r\n\r\n").code(), "bad_request");
    for (path, status, code) in [("/v1/nothing", 404, "no_such_address"), ("/", 404, "no_such_address"), ("/v1/thumbnail?width=5", 405, "bad_method"), ("/v1/status?x=1", 400, "bad_request")] {
        let refused = s.get(path);
        assert_eq!((refused.status, refused.code().as_str()), (status, code), "{path}");
    }
    for (path, status, code) in [
        ("/v1/thumbnail", 400, "bad_request"),
        ("/v1/thumbnail?width=5&type=jpeg", 400, "bad_request"),
        ("/v1/status", 405, "bad_method"),
        ("/v1/thumbnail?width=5&page=2", 422, "no_such_page"),
        ("/v1/convert?format=png&width=2000&enlarge=true", 422, "too_many_pixels"),
    ] {
        let refused = s.post(path, &ppm);
        assert_eq!((refused.status, refused.code().as_str()), (status, code), "{path}");
    }
    let reached = s.status("failed");
    assert_eq!(reached, 2, "the last two had a worker");
    assert_eq!(s.post("/v1/thumbnail?width=5", b"no picture at all").code(), "unsupported");
    assert_eq!(s.post("/v1/thumbnail?width=5", b"P6\n9000 9000\n255\n").code(), "too_many_pixels");
    assert_eq!((s.status("failed"), s.status("done")), (4, 0));
    assert_eq!(end(s.begin("POST /v1/thumbnail?width=5", "", b"")).code(), "length_required");
    // Too large: told before it is sent, and while it is.
    assert_eq!(end(s.begin("POST /v1/thumbnail?width=5", "Content-Length: 1048577\r\n", b"x")).code(), "too_large");
    let chunk = [b"80000\r\n".to_vec(), vec![0; 0x80000], b"\r\n".to_vec()].concat();
    assert_eq!(end(s.begin("POST /v1/thumbnail?width=5", "Transfer-Encoding: chunked\r\n", &chunk.repeat(3))).code(), "too_large");
    assert_eq!(end(s.begin("POST /v1/thumbnail?width=5", "Transfer-Encoding: chunked\r\n", b"zz\r\n")).code(), "bad_request");
    // One that ends in the middle is nobody's.
    let mut cut = s.begin("POST /v1/thumbnail?width=5", &length, &ppm[..100]);
    cut.shutdown(Shutdown::Write).unwrap();
    let mut none = Vec::new();
    let _ = cut.read_to_end(&mut none);
    assert!(none.is_empty());
    until("its line in the log", || s.log().contains(" /v1/thumbnail aborted 100 B in, 0 B out, "));
    assert_eq!((s.status("failed"), s.status("done"), s.status("waiting")), (4, 0, 0));
    assert!(s.is_clean());
}

#[test]
fn full() {
    let s = Server::start(&["--queue", "2", "--connections", "4", "--spool", "100000"]);
    let ppm = picture(100, 100);
    let length = format!("Content-Length: {}\r\n", ppm.len());
    // Two that don't send all of theirs.
    let begun: Vec<TcpStream> = (0..2).map(|_| s.begin("POST /v1/thumbnail?width=5", &length, &ppm[..1000])).collect();
    until("both wait", || s.status("waiting") == 2);
    let refused = s.post("/v1/thumbnail?width=5", &ppm);
    assert_eq!((refused.status, refused.code().as_str(), refused.header("retry-after")), (503, "busy", Some("5")));
    // With two more there are four connections.
    let idle: Vec<TcpStream> = (0..2).map(|_| s.connect()).collect();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(s.get("/health").code(), "busy");
    drop((idle, begun));
    until("they are gone", || s.get("/health").status == 200 && s.status("waiting") == 0);
    // The disk: what is told, and what comes without being told.
    let refused = end(s.begin("POST /v1/thumbnail?width=5", "Content-Length: 100001\r\n", b"x"));
    assert_eq!((refused.status, refused.code().as_str()), (503, "busy"));
    let chunk = [b"8000\r\n".to_vec(), vec![0; 0x8000], b"\r\n".to_vec()].concat();
    assert_eq!(end(s.begin("POST /v1/thumbnail?width=5", "Transfer-Encoding: chunked\r\n", &chunk.repeat(4))).code(), "busy");
    assert_eq!(s.post("/v1/thumbnail?width=5", &ppm).status, 200, "and there is room again");
    assert_eq!((s.status("done"), s.status("failed")), (1, 0));
}

/// What is announced and doesn't come takes no room from who sends his.
#[test]
fn announced_and_not_sent() {
    let s = Server::start(&["--spool", "100000"]);
    let _held: Vec<TcpStream> = (0..5).map(|_| s.begin("POST /v1/thumbnail?width=5", "Content-Length: 90000\r\n", b"x")).collect();
    until("they are there", || s.status("waiting") == 5);
    let made = s.post("/v1/thumbnail?width=5", &picture(150, 100));
    assert_eq!(made.status, 200, "{}", made.text_or_head());
}

/// `check` has the token in its environment: nobody of the same user is to read it there.
#[test]
fn a_check_hides_its_token() {
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = silent.local_addr().unwrap().to_string();
    let mut check = command(&folder()).env("DFV_SERVER_TOKEN", TOKEN).args(["check", "--listen", &at]).spawn().unwrap();
    let client = silent.accept().unwrap();
    // SAFETY: only asks.
    let root = unsafe { libc::geteuid() } == 0;
    let read = std::fs::read(format!("/proc/{}/environ", check.id()));
    assert!(root || read.is_err(), "{:?}", read.map(|text| String::from_utf8_lossy(&text).into_owned()));
    drop((client, silent));
    assert!(!check.wait().unwrap().success());
}

#[test]
fn many_at_once() {
    let s = Server::start(&["--memory", "400M"]);
    let pictures: Vec<Vec<u8>> = (1..5).map(|n| picture(700 * n, 500 * n)).collect();
    std::thread::scope(|scope| {
        for thread in 0..12 {
            let (s, pictures) = (&s, &pictures);
            scope.spawn(move || {
                for i in 0..10 {
                    let ppm = &pictures[(thread * 7 + i) % pictures.len()];
                    let made = s.post("/v1/thumbnail?width=256&height=256", ppm);
                    assert_eq!((made.status, made.size()), (200, (256, 183)), "{}", made.text_or_head());
                }
            });
        }
    });
    assert_eq!((s.status("done"), s.status("failed"), s.status("working"), s.status("waiting")), (120, 0, 0, 0));
    assert!(s.is_clean());
}

/// One that there isn't enough memory for even by itself: tried twice, counted once.
#[test]
fn too_little_memory() {
    let s = Server::start(&["--memory", "200M"]);
    let refused = s.post("/v1/convert?format=png", b"P6\n20000 20000\n255\n");
    assert_eq!((refused.status, refused.code().as_str()), (507, "no_memory"), "{}", refused.text());
    assert!(s.log().contains("1 is made once more, by itself"), "{}", s.log());
    assert_eq!((s.status("failed"), s.status("done"), s.status("waiting"), s.status("working")), (1, 0, 0, 0));
    assert_eq!(s.post("/v1/thumbnail?width=50", &picture(500, 500)).status, 200);
}

/// A drawing that takes more memory to open than a look is given, by a reader that can't be
/// told no: it is made by itself, and one that is a bomb is refused in words.
#[test]
fn a_large_drawing() {
    let s = Server::start(&[]);
    let svg = |inside: &str| format!("<svg xmlns='http://www.w3.org/2000/svg' xmlns:xlink='http://www.w3.org/1999/xlink' width='100' height='100'>{inside}</svg>");
    let shapes: String = (0..200_000).map(|n| format!("<path d='M{} {}l5 5l-3 9z'/>", n % 97, n % 91)).collect();
    let made = s.post("/v1/thumbnail?width=64", svg(&shapes).as_bytes());
    assert_eq!(made.status, 200, "{}", made.head);
    assert_eq!(made.size(), (64, 64));
    assert!(s.log().contains("1 is made once more, by itself"), "{}", s.log());
    let uses: String = (1..12).map(|n| format!("<g id='a{n}'>{}</g>", format!("<use xlink:href='#a{}'/>", n - 1).repeat(10))).collect();
    let bomb = s.post("/v1/thumbnail?width=64", svg(&format!("<defs><rect id='a0' width='9' height='9'/>{uses}</defs><use xlink:href='#a11'/>")).as_bytes());
    assert!(matches!(bomb.status, 415 | 507), "{}", bomb.text());
    assert_eq!((s.status("done"), s.status("failed")), (1, 1));
}

#[test]
fn too_slow_and_given_up() {
    let s = Server::start(&["--convert-timeout", "1", "--jobs", "1", "--queue-timeout", "2"]);
    // (Of 12 megapixels many free cores are done within the second.)
    let ppm = picture(9000, 6000);
    let t = Instant::now();
    let late = s.post(SLOW, &ppm);
    assert_eq!((late.status, late.code().as_str()), (504, "timeout"));
    assert!((900..6000).contains(&t.elapsed().as_millis()), "{:?}", t.elapsed());
    assert_eq!((s.status("failed"), s.status("working")), (1, 0));
    drop(s);

    // A client that goes while its picture is made: the work ends, and the next one's begins.
    let s = Server::start(&["--jobs", "1", "--queue-timeout", "1"]);
    let gone = s.begin(&format!("POST {SLOW}"), &format!("Content-Length: {}\r\n", ppm.len()), &ppm);
    until("it is at work", || s.status("working") == 1);
    // One that has to wait for longer than it may.
    let refused = s.post("/v1/convert?format=avif", &picture(4000, 3000));
    assert_eq!((refused.status, refused.code().as_str()), (503, "busy"), "{}", refused.text());
    drop(gone);
    let t = Instant::now();
    until("it is given up", || s.status("working") == 0);
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    until("its line in the log", || s.log().contains("gone\n"));
    assert_eq!(s.post("/v1/thumbnail?width=5", &picture(50, 50)).status, 200);
}

#[test]
fn how_it_ends() {
    let mut s = Server::start(&["--jobs", "1"]);
    let ppm = picture(1500, 1000);
    let length = format!("Content-Length: {}\r\n", ppm.len());
    let at_work = s.begin("POST /v1/convert?format=avif&lossless=true", &length, &ppm);
    until("it is at work", || s.status("working") == 1);
    let mut waits = s.begin("POST /v1/convert?format=avif&lossless=true", &length, &ppm);
    until("another one waits", || s.status("waiting") == 1);
    // Nobody else uses its folder.
    let second = command(&s.work).output().unwrap();
    assert!(!second.status.success() && String::from_utf8_lossy(&second.stderr).contains("another dfv-server uses it"), "{second:?}");
    s.signal(libc::SIGTERM);
    let mut told = Vec::new();
    let _ = waits.read_to_end(&mut told);
    assert_eq!(Answer::of(&told).code(), "busy");
    let made = end(at_work);
    assert_eq!((made.status, made.size()), (200, (1500, 1000)), "what is begun is finished");
    let t = Instant::now();
    assert!(s.child.wait().unwrap().success());
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    assert!(TcpStream::connect(&s.at).is_err());
    assert!(s.is_clean());
}

/// One that was killed leaves pictures and a folder that nobody can list: the next one
/// clears them away.
#[test]
fn after_a_killed_one() {
    let mut s = Server::start(&[]);
    let _half = s.begin("POST /v1/thumbnail?width=5", "Content-Length: 5000\r\n", &[1; 1000]);
    until("it has begun", || s.status("waiting") == 1);
    s.child.kill().unwrap();
    s.child.wait().unwrap();
    let work = s.work.clone();
    let left = work.join("job-left");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::write(left.join("in"), "x").unwrap();
    // (Root, as in a container, can list what nobody may.)
    assert_eq!(std::fs::metadata(work.join("spool")).unwrap().permissions().mode() & 0o444, 0);
    // SAFETY: only asks.
    assert!(std::fs::read_dir(work.join("spool")).is_err() || unsafe { libc::geteuid() } == 0);
    let next = Server::on(work.clone(), &[], TOKEN);
    assert_eq!(next.post("/v1/thumbnail?width=5", &picture(20, 20)).status, 200);
    assert!(!left.exists());
    let _ = Command::new("chmod").arg("u+r").arg(work.join("spool")).status();
    assert!(std::fs::read_dir(work.join("spool")).unwrap().next().is_none());
}

#[test]
fn on_a_socket() {
    let path = folder().with_extension("sock");
    let s = Server::with(&["--socket", path.to_str().unwrap()], "");
    assert_eq!(s.at, path.to_str().unwrap());
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o660);
    let mut c = UnixStream::connect(&path).unwrap();
    let ppm = picture(50, 40);
    c.write_all(format!("POST /v1/thumbnail?width=10 HTTP/1.1\r\nHost: a\r\nContent-Length: {}\r\n\r\n", ppm.len()).as_bytes()).unwrap();
    c.write_all(&ppm).unwrap();
    assert_eq!(end(c).size(), (10, 8));
    let check = |work: &PathBuf| command(work).args(["check", "--socket", path.to_str().unwrap()]).output().unwrap().status.success();
    assert!(check(&s.work));
    drop(s);
    assert!(!check(&folder()) && path.exists());
    // What a killed one left is no hindrance.
    let s = Server::with(&["--socket", path.to_str().unwrap()], "");
    s.signal(libc::SIGINT);
    until("it takes its socket along", || !path.exists());
}

/// Facts are what the file says, and no fault of the server. (Found with a changed fixture.)
/// (Its one strip might hold that much, or it would be damaged.)
#[test]
fn facts_of_one_that_says_it_is_huge() {
    let high = 4_000_000_000u32;
    let entries: [(u16, u16, u32); 9] = [(256, 4, 8), (257, 4, high), (258, 3, 8), (259, 3, 50000), (262, 3, 1), (273, 4, 200), (277, 3, 1), (278, 4, high), (279, 4, 1_100_000)];
    let mut tiff = b"II*\0\x08\0\0\0\x09\0".to_vec();
    for (tag, kind, value) in entries {
        tiff.extend([&tag.to_le_bytes()[..], &kind.to_le_bytes(), &1u32.to_le_bytes(), &value.to_le_bytes()].concat());
    }
    tiff.resize(1_100_200, 0);
    let s = Server::start(&[]);
    let facts = s.post("/v1/info", &tiff);
    assert!(facts.status == 200 && facts.text().contains("\"width\":8,\"height\":4000000000,"), "{}", facts.text());
    assert_eq!(s.post("/v1/thumbnail?width=60", &tiff).code(), "too_many_pixels");
}

/// As `nice` starts it: its workers go behind it still, and at the very end there is no more.
#[test]
fn started_behind_all_others() {
    for nice in [10, 19] {
        let answer = std::thread::spawn(move || {
            // SAFETY: for this thread, and what it starts.
            assert_eq!(unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, nice) }, 0);
            Server::start(&[]).post("/v1/thumbnail?width=20", &picture(60, 40))
        });
        assert_eq!(answer.join().unwrap().size(), (20, 13), "{nice}");
    }
}

#[test]
fn how_it_starts() {
    let (work, run) = (folder(), |args: &[&str]| command(&folder()).args(args).output().unwrap());
    let said = |args: &[&str]| {
        let out = run(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        String::from_utf8(out.stderr).unwrap()
    };
    assert!(said(&["--listen", "0.0.0.0:0"]).contains("a token is needed"));
    assert!(said(&["--nonsense"]).contains("--nonsense"));
    assert!(said(&["--work", "/proc/nothing"]).contains("working folder /proc/nothing"));
    assert!(run(&["--help"]).status.success() && run(&["--version"]).stdout == b"dfv-server 1.0.0\n");
    assert!(!run(&["check", "--listen", "127.0.0.1:1"]).status.success());
    let s = Server::with(&["--listen", "0.0.0.0:0"], TOKEN);
    let port = s.at.rsplit(':').next().unwrap();
    assert!(run(&["check", "--listen", &format!("127.0.0.1:{port}")]).status.success());
    drop((s, work));
}
