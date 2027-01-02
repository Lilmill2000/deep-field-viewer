//! What is answered under which address: `/health` and `/v1` (ENGINE_DESIGN 3.2), and
//! Imaginary's, whose words `imaginary.rs` knows.

use std::fs::File;
use std::io::Read;
use std::os::fd::AsFd;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use dfv_jobs::json::{self, Obj};
use dfv_jobs::options::{self, Ask, Route};
use dfv_jobs::service::{Code, Fault, Made};

use crate::config::Config;
use crate::http::{self, Bad, Body, Head, Reply, Stream};
use crate::queue::{Picture, Queue, Spool, Times};
use crate::sandbox::Held;
use crate::{imaginary, log};

/// Of the server, whatever the engine's own is.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Bytes of the JSON about one picture.
const INFO: u64 = 4 << 20;

/// Deep Field Viewer's: the engine is the one of that release.
fn engine() -> &'static str {
    let app = include_str!("../../dfv_app/Cargo.toml");
    app.lines().find_map(|line| line.strip_prefix("version = \"")?.split('"').next()).unwrap_or("")
}

pub struct Server {
    pub c: &'static Config,
    pub queue: Queue,
    pub spool: Spool,
    /// `/v1/formats`.
    pub formats: String,
    pub held: Held,
    pub since: Instant,
    /// Requests so far, for their numbers.
    pub requests: AtomicUsize,
    /// Connections that have sent a request and have no answer yet.
    pub busy: AtomicUsize,
}

struct Answer {
    status: u16,
    headers: Vec<(&'static str, String)>,
    content: Content,
    /// For the log.
    kind: String,
}

enum Content {
    Text(String),
    File(File, u64),
}

impl Answer {
    fn json(status: u16, text: String) -> Answer {
        Answer { status, headers: vec![("Content-Type", "application/json".into())], content: Content::Text(text), kind: "application/json".into() }
    }
}

/// What is known of a request while it is answered.
struct Asked {
    number: usize,
    /// For the log.
    route: &'static str,
    /// An error is told as Imaginary does.
    as_imaginary: bool,
    /// Bytes of the body, and whether there may be more of it.
    came: u64,
    unread: bool,
}

/// Counts for as long as it is there.
struct Counted<'a>(&'a AtomicUsize);

impl<'a> Counted<'a> {
    fn new(count: &'a AtomicUsize) -> Counted<'a> {
        count.fetch_add(1, Ordering::SeqCst);
        Counted(count)
    }
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Too many are connected already.
pub fn full(s: &mut dyn Stream) {
    let fault = Fault::new(Code::Busy, "Too many connections. Try again later.");
    let answer = refused(&fault, false);
    let _ = send(s, &answer);
    http::drop_rest(s);
}

/// The same where there is no thread for it: it is told, and nothing of it is waited for.
pub fn no_thread(s: &mut dyn Stream) {
    let _ = send(s, &refused(&Fault::new(Code::Busy, "The server has no thread for this. Try again later."), false));
}

fn send(s: &mut dyn Stream, answer: &Answer) -> std::io::Result<()> {
    let headers: Vec<(&str, &str)> = answer.headers.iter().map(|(name, value)| (*name, value.as_str())).collect();
    let body = match &answer.content {
        Content::Text(text) => Reply::Bytes(text.as_bytes()),
        Content::File(file, length) => Reply::File(file, *length),
    };
    http::answer(s, answer.status, &headers, body)
}

fn refused(fault: &Fault, as_imaginary: bool) -> Answer {
    let (status, text) = if as_imaginary {
        imaginary::told(fault)
    } else {
        let status = fault.code.status();
        let error = Obj::new().put("code", json::str(fault.code.name())).put("message", json::str(&fault.message)).line();
        (status, Obj::new().put("error", error).put("status", status.to_string()).line())
    };
    let mut answer = Answer::json(status, text);
    answer.kind = fault.code.name().into();
    match fault.code {
        Code::Unauthorized => answer.headers.push(("WWW-Authenticate", "Bearer".into())),
        Code::Busy => answer.headers.push(("Retry-After", "5".into())),
        _ => {}
    }
    answer
}

impl Server {
    /// One connection, from its request to the end of its answer.
    pub fn serve(&self, s: &mut dyn Stream) {
        let head = http::read_head(s);
        let _busy = Counted::new(&self.busy);
        let from = Instant::now();
        let number = self.requests.fetch_add(1, Ordering::SeqCst) + 1;
        let mut asked = Asked { number, route: "-", as_imaginary: false, came: 0, unread: true };
        let done = head.and_then(|head| {
            asked.unread = head.body != Body::None;
            self.answer(s, &head, &mut asked)
        });
        let mut answer = match done {
            Ok(answer) => answer,
            Err(Bad::Fault(fault)) => refused(&fault, asked.as_imaginary),
            // (One that came to look whether the door is open isn't worth a line.)
            Err(Bad::Gone(_)) if asked.route == "-" => return,
            Err(Bad::Gone(_)) => {
                return self.log(&asked, "aborted", 0, from, None);
            }
        };
        answer.headers.push(("DFV-Request", number.to_string()));
        let went = match &answer.content {
            Content::Text(text) => text.len() as u64,
            Content::File(_, length) => *length,
        };
        let there = !http::gone(s.as_fd()) && send(s, &answer).is_ok();
        if there && asked.unread {
            http::drop_rest(s);
        }
        self.log(&asked, &answer.kind, went, from, there.then_some(answer.status));
    }

    fn log(&self, asked: &Asked, kind: &str, went: u64, from: Instant, status: Option<u16>) {
        let ms = from.elapsed().as_secs_f64() * 1e3;
        log::Request { number: asked.number as u64, route: asked.route, kind, came: asked.came, went, ms, status }.log();
    }

    fn answer(&self, s: &mut dyn Stream, head: &Head, asked: &mut Asked) -> Result<Answer, Bad> {
        // Web pages have no business with a server on the machine of who looks at them.
        if head.header("origin").is_some() {
            return Err(Fault::new(Code::Forbidden, "Requests of web pages (with an Origin header) are refused.").into());
        }
        let imaginary = imaginary::has(&head.path);
        asked.as_imaginary = imaginary.is_some();
        if head.path == "/health" {
            asked.route = "/health";
            // (Imaginary's clients send their key here, too. No token is needed.)
            method(head, "GET")?;
            if !head.query.split('&').all(|pair| pair.is_empty() || pair.starts_with("key=")) {
                return Err(no_options().into());
            }
            return Ok(Answer::json(200, Obj::new().put("status", json::str("ok")).put("version", json::str(VERSION)).line()));
        }
        if self.c.token.as_ref().is_some_and(|token| !self.sent(head, asked.as_imaginary).is_some_and(|sent| token.is(&sent))) {
            return Err(Fault::new(Code::Unauthorized, "The token is missing, or it is another one.").into());
        }
        if let Some(path) = imaginary {
            asked.route = path;
            let (ask, note) = imaginary::asked(head)?;
            return self.picture(s, head, asked, &ask, note);
        }
        let route = match head.path.as_str() {
            "/v1/status" => {
                asked.route = "/v1/status";
                plain(head)?;
                return Ok(Answer::json(200, self.status()));
            }
            "/v1/formats" => {
                asked.route = "/v1/formats";
                plain(head)?;
                return Ok(Answer::json(200, self.formats.clone()));
            }
            "/v1/info" => {
                asked.route = "/v1/info";
                Route::Info
            }
            "/v1/thumbnail" => {
                asked.route = "/v1/thumbnail";
                Route::Thumbnail
            }
            "/v1/convert" => {
                asked.route = "/v1/convert";
                Route::Convert
            }
            _ => return Err(Fault::new(Code::NoSuchAddress, "There is no such address here.").into()),
        };
        method(head, "POST")?;
        let ask = options::parse(route, &head.query)?;
        self.picture(s, head, asked, &ask, None)
    }

    /// What was sent as the token.
    fn sent(&self, head: &Head, as_imaginary: bool) -> Option<String> {
        let bearer = head.header("authorization").and_then(|value| {
            let (kind, token) = value.split_once(' ')?;
            kind.eq_ignore_ascii_case("bearer").then(|| token.trim_start().to_string())
        });
        if bearer.is_some() || !as_imaginary {
            return bearer;
        }
        let key = || head.query.split('&').find_map(|pair| pair.strip_prefix("key=")).map(decoded);
        head.header("api-key").map(String::from).or_else(key)
    }

    fn status(&self) -> String {
        let counts = self.queue.counts();
        let held = match self.held {
            Held::Full => "full",
            Held::Partial(_) => "partial",
            Held::None(_) => "none",
        };
        Obj::new()
            .put("version", json::str(VERSION))
            .put("engine", json::str(engine()))
            .put("sandbox", json::str(held))
            .put("memory_mb", (self.c.memory >> 20).to_string())
            .put("jobs", self.queue.jobs().to_string())
            .put("working", counts.working.to_string())
            .put("waiting", counts.waiting.to_string())
            .put("done", counts.done.to_string())
            .put("failed", counts.failed.to_string())
            .put("uptime_s", self.since.elapsed().as_secs().to_string())
            .put("max_body", self.c.max_body.to_string())
            .put("max_pixels", self.c.max_pixels.to_string())
            .line()
    }

    /// The picture that is sent, made into what `ask` says.
    fn picture(&self, s: &mut dyn Stream, head: &Head, asked: &mut Asked, ask: &Ask, note: Option<&str>) -> Result<Answer, Bad> {
        method(head, "POST")?;
        let too_large = || Fault::new(Code::TooLarge, format!("The file is larger than the {} bytes that are taken here.", self.c.max_body));
        match head.body {
            Body::None => return Err(Fault::new(Code::LengthRequired, "The picture is missing: it is the body of the request, with a Content-Length or in chunks.").into()),
            Body::Length(length) if length > self.c.max_body => return Err(too_large().into()),
            _ => {}
        }
        let mut ticket = self.queue.enter()?;
        let mut body = self.spool.take()?;
        if let Body::Length(length) = head.body {
            body.fits(length)?;
        }
        http::go_on(s, head)?;
        let mut file = body.file.try_clone().map_err(|e| Fault::new(Code::NoMemory, format!("The file couldn't be put down: {e}")))?;
        let mut came = 0;
        let read = http::read_body(s, head.body, &mut file, self.c.max_body, &mut |bytes| {
            came += bytes;
            body.more(bytes)
        });
        drop(file);
        asked.came = came;
        read.map_err(|bad| match bad {
            Bad::Fault(Fault { code: Code::TooLarge, .. }) => too_large().into(),
            bad => bad,
        })?;
        asked.unread = false;
        let picture = Picture { place: asked.number, ask, file: &body.path, client: s.as_fd(), goes_on: head.goes_on };
        let (made, times) = self.queue.make(&mut ticket, &picture);
        drop(ticket);
        let (made, file) = made?;
        self.made(asked, ask, made, file, times, note).map_err(Bad::from)
    }

    fn made(&self, asked: &Asked, ask: &Ask, made: Made, mut file: File, times: Times, note: Option<&str>) -> Result<Answer, Fault> {
        let lost = |_| Fault::new(Code::Crashed, "What was made couldn't be read.");
        let length = file.metadata().map_err(lost)?.len();
        let ms = |t: std::time::Duration| t.as_secs_f64() * 1e3;
        let timing = ("Server-Timing", format!("queue;dur={:.1}, look;dur={:.1}, work;dur={:.1}", ms(times.queue), ms(times.look), ms(times.work)));
        if ask.route == Route::Info {
            let mut text = String::new();
            (&mut file).take(INFO).read_to_string(&mut text).map_err(lost)?;
            let mut answer = Answer::json(200, if asked.as_imaginary { imaginary::info(&text) } else { text });
            answer.headers.push(timing);
            return Ok(answer);
        }
        let mut headers = vec![
            ("Content-Type", made.mime.to_string()),
            ("Image-Width", made.width.to_string()),
            ("Image-Height", made.height.to_string()),
            ("DFV-Pages", made.pages.to_string()),
            timing,
        ];
        let notes: Vec<&str> = made.note.as_deref().into_iter().chain(note).collect();
        if !notes.is_empty() {
            headers.push(("DFV-Note", notes.join(" ").chars().take(500).collect()));
        }
        Ok(Answer { status: 200, headers, content: Content::File(file, length), kind: made.mime.into() })
    }
}

fn method(head: &Head, wanted: &str) -> Result<(), Fault> {
    match head.method == wanted {
        true => Ok(()),
        false => Err(Fault::new(Code::BadMethod, format!("This address takes {wanted} only."))),
    }
}

/// A request that says nothing but its address.
fn plain(head: &Head) -> Result<(), Fault> {
    method(head, "GET")?;
    match head.query.is_empty() {
        true => Ok(()),
        false => Err(no_options()),
    }
}

fn no_options() -> Fault {
    Fault::new(Code::BadRequest, "There are no options here.")
}

/// A value of a query, without its percent-encoding.
fn decoded(value: &str) -> String {
    let mut out = Vec::new();
    let mut rest = value.as_bytes();
    while let [first, more @ ..] = rest {
        let hex = more.get(..2).filter(|two| *first == b'%' && two.iter().all(u8::is_ascii_hexdigit));
        match hex.and_then(|two| u8::from_str_radix(std::str::from_utf8(two).ok()?, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                rest = &more[2..];
            }
            None => {
                out.push(if *first == b'+' { b' ' } else { *first });
                rest = more;
            }
        }
    }
    String::from_utf8_lossy(&out).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        for version in [VERSION, engine()] {
            assert!(version.split('.').count() == 3 && version.split('.').all(|n| n.parse::<u32>().is_ok()), "{version}");
        }
    }

    #[test]
    fn percent_signs() {
        for (from, to) in [("", ""), ("a%2Bb%3d", "a+b="), ("a+b", "a b"), ("%", "%"), ("%4", "%4"), ("%+1", "% 1"), ("%zz%41", "%zzA"), ("%C3%A4", "\u{e4}")] {
            assert_eq!(decoded(from), to, "{from}");
        }
    }
}
