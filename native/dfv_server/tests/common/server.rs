//! A server of a test's own, and what it answers.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The program, if it isn't the server itself.
pub static PROGRAM: OnceLock<PathBuf> = OnceLock::new();

fn program() -> PathBuf {
    PROGRAM.get().cloned().unwrap_or_else(|| env!("CARGO_BIN_EXE_dfv-server").into())
}

pub const TOKEN: &str = "a-token-for-the-tests";

/// A server of our own, on a port that was free.
pub struct Server {
    pub child: Child,
    pub at: String,
    pub work: PathBuf,
    pub log: Arc<Mutex<String>>,
}

pub struct Answer {
    pub status: u16,
    pub head: String,
    pub body: Vec<u8>,
}

impl Answer {
    pub fn of(bytes: &[u8]) -> Answer {
        let mut rest = bytes;
        while let Some(more) = rest.strip_prefix(b"HTTP/1.1 100 Continue\r\n\r\n") {
            rest = more;
        }
        let at = rest.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or_else(|| panic!("no answer: {:?}", String::from_utf8_lossy(rest)));
        let head = String::from_utf8(rest[..at].to_vec()).unwrap();
        let answer = Answer { status: head[9..12].parse().unwrap(), head, body: rest[at + 4..].to_vec() };
        assert_eq!(answer.header("content-length"), Some(answer.body.len().to_string().as_str()), "{}", answer.head);
        assert_eq!(answer.header("connection"), Some("close"));
        answer
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().skip(1).find_map(|line| line.split_once(": ").filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, value)| value))
    }

    pub fn text(&self) -> &str {
        std::str::from_utf8(&self.body).unwrap()
    }

    pub fn size(&self) -> (u32, u32) {
        let side = |name| self.header(name).unwrap_or_else(|| panic!("{} {}", self.head, String::from_utf8_lossy(&self.body))).parse().unwrap();
        (side("image-width"), side("image-height"))
    }

    /// The error's code.
    pub fn code(&self) -> String {
        let text = self.text();
        assert!(text.ends_with(&format!(",\"status\":{}}}", self.status)), "{text}");
        text.strip_prefix("{\"error\":{\"code\":\"").unwrap_or_else(|| panic!("{text}")).split('"').next().unwrap().into()
    }
}

pub fn command(work: &PathBuf) -> Command {
    let mut command = Command::new(program());
    command.env_clear().env("DFV_SERVER_WORK", work).env("DFV_SERVER_LISTEN", "127.0.0.1:0");
    command
}

pub fn folder() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    PathBuf::from(format!("/var/tmp/dfv-routes-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)))
}

impl Server {
    pub fn start(args: &[&str]) -> Server {
        Server::with(args, TOKEN)
    }

    pub fn with(args: &[&str], token: &str) -> Server {
        Server::on(folder(), args, token)
    }

    pub fn on(work: PathBuf, args: &[&str], token: &str) -> Server {
        let mut child = command(&work).args(args).env("DFV_SERVER_TOKEN", token).stderr(Stdio::piped()).spawn().unwrap();
        let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let (mut at, mut said) = (String::new(), String::new());
        for line in lines.by_ref() {
            let line = line.unwrap();
            said.push_str(&line);
            said.push('\n');
            if let Some((_, rest)) = line.split_once(" on ") {
                at = rest.split(": ").next().unwrap().into();
                break;
            }
        }
        assert!(!at.is_empty(), "it didn't start: {said}");
        let log = Arc::new(Mutex::new(said));
        let to = Arc::clone(&log);
        std::thread::spawn(move || lines.map_while(Result::ok).for_each(|line| to.lock().unwrap().extend([line.as_str(), "\n"])));
        Server { child, at, work, log }
    }

    pub fn connect(&self) -> TcpStream {
        let s = TcpStream::connect(&self.at).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(100))).unwrap();
        s
    }

    /// Send `head`, to which a host and the token are added, and `body`.
    pub fn begin(&self, first: &str, headers: &str, body: &[u8]) -> TcpStream {
        let mut s = self.connect();
        s.write_all(format!("{first} HTTP/1.1\r\nHost: here\r\nAuthorization: Bearer {TOKEN}\r\n{headers}\r\n").as_bytes()).unwrap();
        // (One that is refused early may not take it all.)
        let _ = s.write_all(body);
        s
    }

    pub fn get(&self, path: &str) -> Answer {
        end(self.begin(&format!("GET {path}"), "", b""))
    }

    pub fn post(&self, path: &str, body: &[u8]) -> Answer {
        end(self.begin(&format!("POST {path}"), &format!("Content-Length: {}\r\n", body.len()), body))
    }

    /// A number of `/v1/status`.
    pub fn status(&self, key: &str) -> u64 {
        let answer = self.get("/v1/status");
        let text = answer.text();
        let (_, rest) = text.split_once(&format!("\"{key}\":")).unwrap_or_else(|| panic!("{text}"));
        rest.split([',', '}']).next().unwrap().parse().unwrap()
    }

    pub fn signal(&self, signal: i32) {
        // SAFETY: a child that wasn't waited for.
        unsafe { libc::kill(self.child.id() as i32, signal) };
    }

    pub fn log(&self) -> String {
        self.log.lock().unwrap().clone()
    }

    /// Nothing of a picture is left in its folder. (Spare workers have theirs.)
    pub fn is_clean(&self) -> bool {
        std::fs::read_dir(&self.work).unwrap().all(|one| {
            let path = one.unwrap().path();
            path.ends_with("spool") || std::fs::read_dir(&path).is_ok_and(|mut inside| inside.next().is_none())
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = Command::new("chmod").args(["-R", "u+rwx"]).arg(&self.work).status();
        let _ = std::fs::remove_dir_all(&self.work);
    }
}

pub fn end(mut s: impl Read) -> Answer {
    let mut bytes = Vec::new();
    if let Err(e) = s.read_to_end(&mut bytes) {
        assert!(!bytes.is_empty(), "no answer: {e}");
    }
    Answer::of(&bytes)
}

pub fn until(what: &str, mut done: impl FnMut() -> bool) {
    let t = Instant::now();
    while !done() {
        assert!(t.elapsed() < Duration::from_secs(30), "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A picture as PPM: noise, so that there is work in it.
pub fn picture(w: usize, h: usize) -> Vec<u8> {
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    let mut x = 1u64;
    out.extend((0..w * h * 3).map(|_| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 30) as u8
    }));
    out
}

impl Answer {
    pub fn text_or_head(&self) -> String {
        format!("{}\n{}", self.head, String::from_utf8_lossy(&self.body[..self.body.len().min(300)]))
    }
}
