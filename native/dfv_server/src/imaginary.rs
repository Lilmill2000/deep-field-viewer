//! The addresses of Imaginary, for programs that were written for that (ENGINE_DESIGN 3.5
//! and 14). What it makes of its options was tried out on the real one, aio-imaginary of
//! 2026-12-18; native/ci/server_imaginary.py holds the two side by side.

use std::collections::HashSet;

use dfv_engine::fit::{Mode, Want};
use dfv_engine::meta::Remove;
use dfv_jobs::ask::{Colour, Subsampling};
use dfv_jobs::json;
use dfv_jobs::options::{ext_of, Ask, Format, Route};
use dfv_jobs::service::{Code, Fault};

use crate::http::Head;

const CENTRE: &str = "smartcrop: the middle of the picture, whatever is in it";
const NO_BORDER: &str = "resize: the picture without a border, so one side may be shorter than asked";

/// Its addresses that are answered (`/health` is ours).
pub const PATHS: [&str; 9] = ["/pipeline", "/convert", "/autorotate", "/fit", "/resize", "/thumbnail", "/crop", "/smartcrop", "/info"];
/// Those that it has and this one hasn't: 501, not 404. Their names are operations, too.
pub const LEFT_OUT: [&str; 9] = ["/extract", "/rotate", "/enlarge", "/zoom", "/blur", "/flip", "/flop", "/watermark", "/watermarkimage"];

/// The largest side that can be asked for. (A larger one says "no limit" where nothing is
/// made larger.)
const SIDE: u32 = 32768;
/// The quality when none is named, and when it is none.
const QUALITY: u8 = 75;
/// Operations in one pipeline.
const OPERATIONS: usize = 10;

fn bad(message: impl Into<String>) -> Fault {
    Fault::new(Code::BadRequest, message)
}

fn left_out(what: &str) -> Fault {
    Fault::new(Code::NotAvailable, format!("{what} is not available here"))
}

/// `path`, if it is one of Imaginary's.
pub fn has(path: &str) -> Option<&'static str> {
    PATHS.into_iter().chain(LEFT_OUT).find(|one| *one == path)
}

/// Its words for what there is to do, in ours; and what is to be told of it (`DFV-Note`).
pub fn asked(head: &Head) -> Result<(Ask, Option<&'static str>), Fault> {
    let what = head.path.strip_prefix('/').unwrap_or_default();
    if LEFT_OUT.contains(&head.path.as_str()) {
        return Err(left_out(&head.path));
    }
    if has(&head.path).is_none() {
        return Err(Fault::new(Code::NoSuchAddress, "Not found"));
    }
    if head.method != "POST" {
        return Err(Fault::new(Code::BadMethod, "Only POST, with the picture as the body"));
    }
    if head.header("content-type").is_some_and(|kind| kind.trim_start().to_ascii_lowercase().starts_with("multipart/")) {
        return Err(left_out("A multipart body"));
    }
    let given = query(&head.query)?;
    if let Some((name, _)) = given.iter().find(|(name, _)| matches!(name.as_str(), "url" | "file")) {
        return Err(left_out(&format!("\"{name}\"")));
    }
    // (Ours, which it passes over: what can't be known without is refused in words that ask for it.)
    let ext = given.iter().find(|(name, _)| name == "name").and_then(|(_, v)| ext_of(v));
    let (ask, note) = ours(what, given, head.header("accept").unwrap_or_default())?;
    Ok((Ask { ext, ..ask }, note))
}

fn ours(what: &str, given: Vec<(String, String)>, accept: &str) -> Result<(Ask, Option<&'static str>), Fault> {
    if what == "pipeline" {
        // (As there: the first one counts.)
        let text = given.iter().find(|(name, _)| name == "operations").map_or("", |(_, v)| v.as_str());
        return folded(&operations(text, accept)?);
    }
    let all: Vec<(String, Value)> = given.into_iter().map(|(name, v)| (name, Value::Text(v))).collect();
    let options = Options::read(&all, accept)?;
    if what == "info" {
        return Ok((Ask::new(Route::Info), None));
    }
    folded(&[step(what, &options)?])
}

/// Its answer to `/info`, from ours (`service::info`).
pub fn info(ours: &str) -> String {
    let Ok(Value::Object(all)) = parse(ours) else { return "{}".into() };
    let get = |name: &str| all.iter().find(|(n, _)| n == name).map(|(_, v)| v);
    let number = |name| match get(name) {
        Some(Value::Number(n)) => *n as u64,
        _ => 0,
    };
    let text = |name| match get(name) {
        Some(Value::Text(t)) => t.as_str(),
        _ => "",
    };
    let yes = |name| matches!(get(name), Some(Value::Bool(true)));
    // (There the size is the stored one, and the caller turns it.)
    let (turn, mut size) = (number("turn"), (number("width"), number("height")));
    if (5..=8).contains(&turn) {
        size = (size.1, size.0);
    }
    let (grey, alpha) = (yes("grey"), yes("alpha"));
    let mut o = json::Obj::new();
    o.put("width", size.0.to_string())
        .put("height", size.1.to_string())
        .put("type", json::str(text("kind")))
        .put("space", json::str(if grey { "b-w" } else { "srgb" }))
        .put("hasAlpha", alpha.to_string())
        .put("hasProfile", (number("icc_len") > 0).to_string())
        .put("channels", (if grey { 1 } else { 3 } + u32::from(alpha)).to_string())
        // (None, where the picture is stored upright.)
        .put("orientation", (if turn > 1 { turn } else { 0 }).to_string());
    o.line()
}

/// Its status and its JSON for what went wrong.
pub fn told(fault: &Fault) -> (u16, String) {
    let status = match fault.code {
        Code::Unsupported => 406,
        Code::Damaged | Code::NoSuchPage | Code::LengthRequired => 400,
        code => code.status(),
    };
    let mut o = json::Obj::new();
    o.put("message", json::str(&fault.message)).put("status", status.to_string());
    (status, o.line())
}

/// What one operation does to the picture's size.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shape {
    Same,
    /// No larger than this; None: no limit.
    Inside(Option<u32>, Option<u32>),
    /// Anything else. Nothing can go before it or after it.
    Alone(Want),
}

/// One operation.
#[derive(Clone, Debug, PartialEq)]
struct Step {
    shape: Shape,
    /// It makes the picture upright first.
    turns: bool,
    format: Option<Format>,
    quality: u8,
    strip: bool,
    note: Option<&'static str>,
}

fn step(name: &str, o: &Options) -> Result<Step, Fault> {
    let (w, h) = (Some(o.width).filter(|n| *n > 0), Some(o.height).filter(|n| *n > 0));
    let mut note = None;
    let want = |width, height, mode, enlarge| Shape::Alone(Want { width, height, mode, enlarge });
    // (A side that isn't named stays as long as it is: nothing is made smaller then.)
    let cut = || match (w, h) {
        (Some(_), Some(_)) => want(w, h, Mode::Fill, false),
        _ => want(w.or(Some(SIDE)), h.or(Some(SIDE)), Mode::Cover, false),
    };
    let one = || if w.or(h).is_some() { Ok(()) } else { Err(bad("Missing required param: height or width")) };
    let shape = match name {
        "autorotate" => Shape::Same,
        "fit" if w.is_none() || h.is_none() => return Err(bad("Missing required params: height, width")),
        "fit" if o.force => want(w, h, Mode::Inside, true),
        "fit" => Shape::Inside(w, h),
        "crop" | "smartcrop" if o.force && (w.is_none() || h.is_none()) => {
            one()?;
            // (The other side stays as long as it is.)
            want(w.or(Some(SIDE)), h.or(Some(SIDE)), Mode::Stretch, false)
        }
        "resize" | "crop" | "smartcrop" if o.force => {
            one()?;
            want(w, h, Mode::Stretch, true)
        }
        "crop" | "smartcrop" => {
            one()?;
            note = (name == "smartcrop").then_some(CENTRE);
            cut()
        }
        "resize" => {
            one()?;
            if o.crop {
                cut()
            } else {
                // (There the rest of the box is filled with a border.)
                note = (w.is_some() && h.is_some()).then_some(NO_BORDER);
                Shape::Inside(w, h)
            }
        }
        "convert" if o.format.is_none() => return Err(bad("Missing required param: type")),
        "convert" if w.or(h).is_none() => Shape::Same,
        "thumbnail" | "convert" => {
            one()?;
            want(w, h, Mode::Stretch, true)
        }
        _ if LEFT_OUT.iter().any(|path| path[1..].eq_ignore_ascii_case(name)) => return Err(left_out(&format!("\"{name}\""))),
        _ => return Err(bad(format!("Unsupported operation name: {name}"))),
    };
    if matches!(shape, Shape::Alone(Want { width, height, .. }) if width.max(height) > Some(SIDE)) {
        return Err(bad(format!("No side can be longer than {SIDE}")));
    }
    Ok(Step { shape, turns: name == "autorotate" || !o.no_rotation, format: o.format, quality: o.quality, strip: o.strip, note })
}

/// The operations as one job.
fn folded(steps: &[Step]) -> Result<(Ask, Option<&'static str>), Fault> {
    let apart = || Fault::new(Code::NotAvailable, "These operations can't be done in one go");
    let (mut shape, mut upright) = (Shape::Same, false);
    for step in steps {
        // (A box for the picture as it lies in the file would be one for its other sides.)
        if step.turns && !upright {
            if matches!(shape, Shape::Inside(w, h) if w != h) || matches!(shape, Shape::Alone(_)) {
                return Err(apart());
            }
            upright = true;
        }
        shape = match (shape, step.shape) {
            (any, Shape::Same) | (Shape::Same, any) => any,
            (Shape::Inside(w, h), Shape::Inside(w2, h2)) => {
                let less = |a: Option<u32>, b: Option<u32>| a.into_iter().chain(b).min();
                Shape::Inside(less(w, w2), less(h, h2))
            }
            _ => return Err(apart()),
        };
    }
    let side = |n: Option<u32>| n.map(|n| n.min(SIDE));
    let want = match shape {
        Shape::Same => None,
        Shape::Inside(w, h) => Some(Want { width: side(w), height: side(h), mode: Mode::Inside, enlarge: false }),
        Shape::Alone(want) => Some(Want { width: side(want.width), height: side(want.height), ..want }),
    };
    // (What one has made is what the next gets: the format stays, and so does what is gone.)
    let format = steps.iter().rev().find_map(|s| s.format).unwrap_or(Format::Same);
    let strip = steps.iter().any(|s| s.strip);
    let quality = steps.last().map_or(QUALITY, |s| s.quality);
    let mut ask = Ask { want, format, quality: Some(quality), own_quality: true, ..Ask::new(Route::Thumbnail) };
    if quality >= 90 {
        // (As libvips does.)
        ask.subsampling = Some(Subsampling::S444);
    }
    if !strip {
        // (A picture that keeps its details keeps its profile.)
        ask.colour = Colour::Auto;
        ask.remove = Remove { location: false, all: false };
    }
    Ok((ask, steps.iter().rev().find_map(|s| s.note)))
}

/// What is read of an operation's options. Those that only Imaginary knows are passed
/// over, but for the ones that would make another picture.
#[derive(Clone, Debug, PartialEq)]
struct Options {
    width: u32,
    height: u32,
    quality: u8,
    format: Option<Format>,
    strip: bool,
    no_rotation: bool,
    force: bool,
    /// `nocrop=false`.
    crop: bool,
}

impl Options {
    fn read(given: &[(String, Value)], accept: &str) -> Result<Options, Fault> {
        let mut o = Options { width: 0, height: 0, quality: QUALITY, format: None, strip: false, no_rotation: false, force: false, crop: false };
        for (n, (name, value)) in given.iter().enumerate() {
            // (As there: the first one counts.)
            if given[..n].iter().any(|(before, _)| before == name) {
                continue;
            }
            let wrong = || bad(format!("The value of \"{name}\" can't be used"));
            let number = || value.number().ok_or_else(wrong);
            let flag = || value.flag().ok_or_else(wrong);
            let text = || if let Value::Text(t) = value { Ok(t.as_str()) } else { Err(wrong()) };
            // (To pass these over would give another picture than the one asked for.)
            let refused = |is: bool| if is { Err(left_out(&format!("\"{name}\""))) } else { Ok(()) };
            match name.as_str() {
                "width" => o.width = number()?,
                "height" => o.height = number()?,
                "quality" => o.quality = u8::try_from(number()?).ok().filter(|q| (1..=100).contains(q)).unwrap_or(QUALITY),
                "type" => o.format = format(text()?, accept)?,
                "stripmeta" => o.strip = flag()?,
                "norotation" => o.no_rotation = flag()?,
                "force" => o.force = flag()?,
                "nocrop" => o.crop = !flag()?,
                "flip" | "flop" => refused(flag()?)?,
                "rotate" | "sigma" | "minampl" => refused(number()? > 0)?,
                "aspectratio" => refused(!text()?.is_empty())?,
                "colorspace" => refused(text()?.eq_ignore_ascii_case("bw"))?,
                "gravity" => refused(!matches!(text()?.to_ascii_lowercase().as_str(), "" | "centre" | "center" | "smart"))?,
                _ => {}
            }
        }
        Ok(o)
    }
}

/// The value of `type`; None: none is named.
fn format(name: &str, accept: &str) -> Result<Option<Format>, Fault> {
    Ok(Some(Format::Key(match name.to_ascii_lowercase().as_str() {
        "" => return Ok(None),
        "jpeg" => "jpeg",
        "png" => "png",
        "webp" => "webp",
        "tiff" => "tiff",
        // The first that the client takes, of these.
        "auto" => {
            let kind = |one: &str| match one.split(';').next().unwrap_or_default().trim() {
                "image/webp" => Some("webp"),
                "image/png" => Some("png"),
                "image/jpeg" => Some("jpeg"),
                _ => None,
            };
            match accept.split(',').find_map(kind) {
                Some(key) => key,
                None => return Ok(None),
            }
        }
        _ => return Err(bad("Unsupported output image format")),
    })))
}

/// The steps of `/pipeline`, from its JSON.
fn operations(text: &str, accept: &str) -> Result<Vec<Step>, Fault> {
    let wrong = || bad("Missing or invalid pipeline operations JSON");
    let Ok(Value::List(all)) = parse(text) else { return Err(wrong()) };
    if all.is_empty() {
        return Err(wrong());
    }
    if all.len() > OPERATIONS {
        return Err(bad("Maximum allowed pipeline operations exceeded"));
    }
    let mut steps = Vec::new();
    for one in all {
        let Value::Object(keys) = one else { return Err(wrong()) };
        let (mut name, mut params) = (String::new(), Vec::new());
        for (key, value) in keys {
            // (Go's JSON takes the names of fields in any letters.)
            match (key.to_ascii_lowercase().as_str(), value) {
                ("operation", Value::Text(t)) => name = t,
                ("params", Value::Object(all)) => params = all,
                ("operation" | "params" | "ignore_failure", Value::Null) | ("ignore_failure", Value::Bool(_)) => {}
                ("operation" | "params" | "ignore_failure", _) => return Err(wrong()),
                _ => return Err(bad(format!("Unknown field \"{key}\" in the pipeline operations JSON"))),
            }
        }
        steps.push(step(&name, &Options::read(&params, accept)?)?);
    }
    Ok(steps)
}

/// The names and values of an address's query.
fn query(text: &str) -> Result<Vec<(String, String)>, Fault> {
    let plain = |s: &str| unescaped(s).ok_or_else(|| bad("The address is not encoded as it should be"));
    text.split('&')
        .filter(|one| !one.is_empty())
        .map(|one| {
            let (name, value) = one.split_once('=').unwrap_or((one, ""));
            Ok((plain(name)?, plain(value)?))
        })
        .collect()
}

fn unescaped(s: &str) -> Option<String> {
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'+' => b' ',
            b'%' => {
                let mut digit = || char::from(bytes.next()?).to_digit(16);
                (digit()? * 16 + digit()?) as u8
            }
            b => b,
        });
    }
    String::from_utf8(out).ok()
}

/// What JSON can hold.
#[derive(Clone, Debug, PartialEq)]
enum Value {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    List(Vec<Value>),
    Object(Vec<(String, Value)>),
}

impl Value {
    /// To the nearest, without its sign, as there. (In JSON it is cut off there, and one
    /// below 0 has no meaning.)
    fn number(&self) -> Option<u32> {
        let n = match self {
            Value::Number(n) if *n >= 0.0 => n.trunc(),
            Value::Text(t) if t.is_empty() => 0.0,
            Value::Text(t) => t.parse::<f64>().ok()?.abs().round(),
            _ => return None,
        };
        // (More than there is room for becomes the most.)
        n.is_finite().then_some(n as u32)
    }

    fn flag(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            Value::Text(t) => match t.as_str() {
                "1" | "t" | "T" | "true" | "TRUE" | "True" => Some(true),
                "" | "0" | "f" | "F" | "false" | "FALSE" | "False" => Some(false),
                _ => None,
            },
            _ => None,
        }
    }
}

/// JSON read by hand, as `dfv_jobs::json` writes it: strict, and no deeper than 8.
fn parse(text: &str) -> Result<Value, ()> {
    let mut r = Reader { text, at: 0 };
    let value = r.value(8)?;
    r.space();
    if r.at == text.len() { Ok(value) } else { Err(()) }
}

struct Reader<'a> {
    text: &'a str,
    /// Always where a character begins.
    at: usize,
}

impl Reader<'_> {
    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    /// `what`, if it comes next.
    fn takes(&mut self, what: &str) -> bool {
        let there = self.text[self.at..].starts_with(what);
        self.at += if there { what.len() } else { 0 };
        there
    }

    fn value(&mut self, deep: u32) -> Result<Value, ()> {
        let deep = deep.checked_sub(1).ok_or(())?;
        self.space();
        match self.peek().ok_or(())? {
            b'n' if self.takes("null") => Ok(Value::Null),
            b't' if self.takes("true") => Ok(Value::Bool(true)),
            b'f' if self.takes("false") => Ok(Value::Bool(false)),
            b'"' => self.string().map(Value::Text),
            b'[' => {
                let mut all = Vec::new();
                self.each("]", |r| {
                    all.push(r.value(deep)?);
                    Ok(())
                })?;
                Ok(Value::List(all))
            }
            b'{' => {
                let mut all: Vec<(String, Value)> = Vec::new();
                self.each("}", |r| {
                    r.space();
                    let name = r.string()?;
                    r.space();
                    if !r.takes(":") {
                        return Err(());
                    }
                    let value = r.value(deep)?;
                    // (As in Go: the last one counts.)
                    all.push((name, value));
                    Ok(())
                })?;
                // (Of two with one name the last counts.)
                let mut seen = HashSet::new();
                all.reverse();
                all.retain(|(name, _)| seen.insert(name.clone()));
                all.reverse();
                Ok(Value::Object(all))
            }
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err(()),
        }
    }

    /// What is between a bracket, which is next, and `end`, with commas.
    fn each(&mut self, end: &str, mut one: impl FnMut(&mut Self) -> Result<(), ()>) -> Result<(), ()> {
        self.at += 1;
        self.space();
        if self.takes(end) {
            return Ok(());
        }
        loop {
            one(self)?;
            self.space();
            if self.takes(end) {
                return Ok(());
            }
            if !self.takes(",") {
                return Err(());
            }
        }
    }

    fn number(&mut self) -> Result<Value, ()> {
        let rest = &self.text[self.at..];
        let text = &rest[..rest.find(|c: char| !matches!(c, '0'..='9' | '-' | '+' | '.' | 'e' | 'E')).unwrap_or(rest.len())];
        let digits = text.strip_prefix('-').unwrap_or(text);
        // (Rust takes "01", "1." and "+1", JSON doesn't.)
        let whole = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
        let after = &digits[whole..];
        if whole == 0 || whole > 1 && digits.starts_with('0') || after.starts_with('.') && !after[1..].starts_with(|c: char| c.is_ascii_digit()) {
            return Err(());
        }
        let n = text.parse::<f64>().ok().filter(|n| n.is_finite()).ok_or(())?;
        self.at += text.len();
        Ok(Value::Number(n))
    }

    fn string(&mut self) -> Result<String, ()> {
        if !self.takes("\"") {
            return Err(());
        }
        let mut out = String::new();
        loop {
            let c = self.text[self.at..].chars().next().ok_or(())?;
            self.at += c.len_utf8();
            match c {
                '"' => return Ok(out),
                '\\' => {
                    let c = self.peek().ok_or(())?;
                    self.at += 1;
                    out.push(match c {
                        b'"' | b'\\' | b'/' => char::from(c),
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'u' => self.point()?,
                        _ => return Err(()),
                    });
                }
                '\0'..='\u{1f}' => return Err(()),
                c => out.push(c),
            }
        }
    }

    /// Behind "\u": four digits, or two times four for what is beyond U+FFFF.
    fn point(&mut self) -> Result<char, ()> {
        let high = self.digits()?;
        if !(0xD800..0xDC00).contains(&high) {
            return char::from_u32(high).ok_or(());
        }
        let low = if self.takes("\\u") { self.digits()? } else { 0 };
        if !(0xDC00..0xE000).contains(&low) {
            return Err(());
        }
        char::from_u32(0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00)).ok_or(())
    }

    fn digits(&mut self) -> Result<u32, ()> {
        let four = self.text.get(self.at..self.at + 4).filter(|s| s.bytes().all(|b| b.is_ascii_hexdigit())).ok_or(())?;
        self.at += 4;
        u32::from_str_radix(four, 16).map_err(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Body;

    fn head(path: &str, query: &str) -> Head {
        Head { method: "POST".into(), path: path.into(), query: query.into(), headers: Vec::new(), body: Body::Length(1), goes_on: true }
    }

    fn code(path: &str, query: &str) -> Code {
        asked(&head(path, query)).expect_err(&format!("{path}?{query}")).code
    }

    fn good(path: &str, query: &str) -> Ask {
        asked(&head(path, query)).unwrap_or_else(|f| panic!("{path}?{query}: {f:?}")).0
    }

    /// The pipeline's operations, as a query.
    fn pipe(operations: &str) -> String {
        let all: String = operations.bytes().map(|b| format!("%{b:02X}")).collect();
        format!("key=x&operations={all}")
    }

    fn size(ask: &Ask, full: (u32, u32)) -> (u32, u32) {
        ask.want.map_or(full, |want| want.size(full))
    }

    /// The sizes that the real one gave, of 600 x 400.
    #[test]
    fn sizes_are_its_own() {
        for (path, query, to) in [
            ("/resize", "width=100", (100, 67)),
            ("/resize", "height=100", (150, 100)),
            ("/resize", "width=900", (600, 400)),
            ("/resize", "width=100.6", (101, 67)),
            ("/resize", "width=-5", (5, 3)),
            ("/resize", "width=1e2", (100, 67)),
            ("/resize", "width=40000", (600, 400)),
            ("/resize", "width=300&height=100&force=true", (300, 100)),
            ("/resize", "width=900&height=900&force=true", (900, 900)),
            ("/resize", "width=300&height=100&nocrop=false", (300, 100)),
            ("/fit", "width=300&height=100", (150, 100)),
            ("/fit", "width=100&height=300", (100, 67)),
            ("/fit", "width=900&height=100", (150, 100)),
            ("/fit", "width=900&height=900", (600, 400)),
            ("/fit", "width=900&height=900&force=true", (900, 600)),
            ("/thumbnail", "width=100", (100, 67)),
            ("/thumbnail", "width=900", (900, 600)),
            ("/thumbnail", "height=900", (1350, 900)),
            ("/thumbnail", "width=300&height=100", (300, 100)),
            ("/thumbnail", "width=900&height=900", (900, 900)),
            ("/crop", "width=100", (100, 400)),
            ("/crop", "height=100", (600, 100)),
            ("/crop", "width=900", (600, 400)),
            ("/crop", "width=300&height=100", (300, 100)),
            ("/crop", "width=900&height=900", (600, 400)),
            ("/crop", "width=900&height=100", (900, 100)),
            ("/smartcrop", "width=100&height=900", (100, 900)),
            ("/crop", "width=900&height=900&force=true", (900, 900)),
            ("/crop", "width=100&force=true", (100, 400)),
            ("/smartcrop", "width=100&height=300", (100, 300)),
            ("/autorotate", "width=100", (600, 400)),
            ("/convert", "type=png", (600, 400)),
            ("/convert", "type=png&width=100", (100, 67)),
        ] {
            assert_eq!(size(&good(path, query), (600, 400)), to, "{path}?{query}");
        }
    }

    #[test]
    fn options_as_it_takes_them() {
        let ask = good("/fit", "width=256&height=256&zzz=1&quality=80&type=webp&stripmeta=true&norotation=true&key=k");
        assert_eq!((ask.format, ask.quality, ask.own_quality), (Format::Key("webp"), Some(80), true));
        assert!(ask.remove.all && ask.colour == Colour::Srgb);
        let ask = good("/fit", "width=256&height=256");
        assert_eq!((ask.format, ask.quality, ask.remove.all, ask.colour), (Format::Same, Some(75), false, Colour::Auto));
        // (Ours: a kind that only its name tells.)
        for (path, query) in [("/fit", "width=256&height=256"), ("/info", ""), ("/pipeline", r#"operations=[{"operation":"autorotate"}]"#)] {
            assert_eq!((good(path, query).ext, good(path, &format!("{query}&name=a.WBMP")).ext, good(path, &format!("{query}&name=b.exe")).ext), (None, Some("wbmp".into()), None), "{path}");
        }
        for (quality, is) in [("0", 75), ("200", 75), ("", 75), ("1", 1), ("100", 100), ("79.6", 80)] {
            assert_eq!(good("/resize", &format!("width=9&quality={quality}")).quality, Some(is), "{quality}");
        }
        for (quality, is) in [("89", Subsampling::S420), ("90", Subsampling::S444)] {
            assert_eq!(good("/resize", &format!("width=9&quality={quality}")).subsampling, Some(is), "{quality}");
        }
        assert_eq!(good("/resize", "width=9&width=x").want.unwrap().width, Some(9), "the first one counts");
        assert_eq!(good("/resize", "width=9&type=JPEG").format, Format::Key("jpeg"));
        let mut auto = head("/convert", "type=auto");
        assert_eq!(asked(&auto).unwrap_err().code, Code::BadRequest);
        auto.headers.push(("accept".into(), "text/html, image/webp;q=0.9, image/png".into()));
        assert_eq!(asked(&auto).unwrap().0.format, Format::Key("webp"));
        assert_eq!(good("/info", "").route, Route::Info);
    }

    #[test]
    fn what_it_refuses() {
        for query in ["", "width=", "width=abc", "width=nan", "width=inf", "width=5&quality=abc", "width=5&stripmeta=maybe", "width=5&type=foo", "width=5&type=jpg", "width=5&type=gif", "width=5&a=%zz", "width=5&a=%f", "width=5&a=%ff", "width=40000&force=1"] {
            assert_eq!(code("/resize", query), Code::BadRequest, "{query}");
        }
        for query in ["width=5", "height=5", ""] {
            assert_eq!(code("/fit", query), Code::BadRequest, "{query}");
        }
        assert_eq!(code("/convert", "width=5"), Code::BadRequest);
        for query in ["url=http://x/", "file=a", "flip=true", "rotate=90", "sigma=3", "colorspace=bw", "gravity=north", "aspectratio=16:9"] {
            assert_eq!(code("/resize", &format!("width=5&{query}")), Code::NotAvailable, "{query}");
        }
        good("/resize", "width=5&flip=false&rotate=0&sigma=0&colorspace=srgb&gravity=smart");
        for path in LEFT_OUT {
            assert_eq!(code(path, "width=5"), Code::NotAvailable, "{path}");
        }
        for path in ["/", "", "/nope", "/Fit", "/fit/", "//fit"] {
            assert_eq!(code(path, "width=5"), Code::NoSuchAddress, "{path}");
        }
        let mut get = head("/fit", "width=5&height=5");
        get.method = "GET".into();
        assert_eq!(asked(&get).unwrap_err().code, Code::BadMethod);
        get.method = "POST".into();
        get.headers.push(("content-type".into(), "Multipart/form-data; boundary=x".into()));
        assert_eq!(asked(&get).unwrap_err().code, Code::NotAvailable);
    }

    #[test]
    fn nextclouds_pipelines() {
        let last = |op: &str| format!(r#"{{"operation":"{op}","params":{{"width":256,"height":200,"stripmeta":"true","type":"jpeg","norotation":"true","quality":"80"}}}}"#);
        let first = r#"{"operation":"fit","params":{"width":256,"height":256,"stripmeta":"false","type":"jpeg","norotation":"true","quality":"100"}}"#;
        let turn = r#"{"operation":"autorotate"}"#;
        for all in [last("fit"), format!("{turn},{}", last("fit")), format!("{first},{turn},{}", last("fit"))] {
            let (ask, note) = asked(&head("/pipeline", &pipe(&format!("[{all}]")))).unwrap();
            assert_eq!(ask.want, Some(Want { width: Some(256), height: Some(200), mode: Mode::Inside, enlarge: false }), "{all}");
            assert_eq!((ask.format, ask.quality, ask.remove.all, note), (Format::Key("jpeg"), Some(80), true, None), "{all}");
        }
        let (ask, note) = asked(&head("/pipeline", &pipe(&format!("[{turn},{}]", last("smartcrop"))))).unwrap();
        assert_eq!((size(&ask, (600, 400)), note), ((256, 200), Some(CENTRE)));
        let convert = r#"{"operation":"convert","params":{"type":"png"}}"#;
        let ask = good("/pipeline", &pipe(&format!("[{convert},{}]", last("fit").replace("jpeg", "png"))));
        assert_eq!((ask.format, size(&ask, (600, 400))), (Format::Key("png"), (256, 171)));
    }

    #[test]
    fn pipelines() {
        let fit = |w: u32, h: u32, more: &str| format!(r#"{{"operation":"fit","params":{{"width":{w},"height":{h}{more}}}}}"#);
        let resize = |more: &str| format!(r#"{{"operation":"resize","params":{{{more}}}}}"#);
        // The smaller box counts; the format stays what one before has made of it.
        let ask = good("/pipeline", &pipe(&format!("[{},{}]", resize(r#""width":100,"type":"png""#), fit(400, 50, ""))));
        assert_eq!((ask.want.unwrap().width, ask.want.unwrap().height, ask.format), (Some(100), Some(50), Format::Key("png")));
        let ten = vec![resize(r#""width":50"#); 10].join(",");
        assert_eq!(size(&good("/pipeline", &pipe(&format!("[{ten}]"))), (600, 400)), (50, 33));
        good("/pipeline", &pipe(r#" [ {"Operation" : "fit", "PARAMS":{"width":"9","height":9.7, "x":[{"y":null}]}, "ignore_failure":true} ] "#));
        // Not in one go.
        for all in [
            format!("{},{}", fit(300, 200, r#","norotation":true"#), r#"{"operation":"autorotate"}"#),
            format!(r#"{{"operation":"crop","params":{{"width":9}}}},{}"#, fit(5, 5, "")),
            format!(r#"{},{{"operation":"thumbnail","params":{{"width":9}}}}"#, fit(5, 5, "")),
            r#"{"operation":"rotate","params":{"rotate":90}}"#.into(),
            r#"{"operation":"watermarkImage"}"#.into(),
        ] {
            assert_eq!(code("/pipeline", &pipe(&format!("[{all}]"))), Code::NotAvailable, "{all}");
        }
        for text in ["", "[", "{}", "[]", "[{}]", "[1]", "null", r#"[{"operation":"nope"}]"#, r#"[{"operation":"info"}]"#, r#"[{"operation":"fit"}]"#, r#"[{"operation":"autorotate","foo":1}]"#, r#"[{"operation":"fit","params":[1]}]"#, r#"[{"operation":"autorotate"}] x"#] {
            assert_eq!(code("/pipeline", &pipe(text)), Code::BadRequest, "{text}");
        }
        for more in [r#""width":true"#, r#""width":null"#, r#""width":-5"#, r#""width":5,"stripmeta":1"#, r#""width":5,"type":3"#] {
            assert_eq!(code("/pipeline", &pipe(&format!("[{}]", resize(more)))), Code::BadRequest, "{more}");
        }
        assert_eq!(code("/pipeline", ""), Code::BadRequest);
        assert_eq!(code("/pipeline", &pipe(&format!("[{ten},{ten}]"))), Code::BadRequest);
    }

    #[test]
    fn json_is_read() {
        for (text, is) in [
            ("0", Value::Number(0.0)),
            ("-1.5e2", Value::Number(-150.0)),
            (r#""a\"\\\/\n\u00e9\ud83d\ude00é""#, Value::Text("a\"\\/\né\u{1F600}é".into())),
            ("[1, [], {}]", Value::List(vec![Value::Number(1.0), Value::List(vec![]), Value::Object(vec![])])),
            (r#"{"a":1,"a":true}"#, Value::Object(vec![("a".into(), Value::Bool(true))])),
        ] {
            assert_eq!(parse(text), Ok(is), "{text}");
        }
        let deep = "[".repeat(100_000);
        for text in ["", " ", "01", "+1", "1.", ".5", "-", "1e999", "1e", "tru", "nul", "[1,]", "[1 2]", "{,}", "{a:1}", r#"{"a"}"#, r#"{"a":}"#, r#"""#, r#""\x""#, r#""\u12""#, r#""\u+123""#, r#""\ud800""#, r#""\ud800\u0041""#, r#""\udc00""#, "\"\n\"", "\"é", "1 1", &deep] {
            assert_eq!(parse(text), Err(()), "{}", &text[..text.len().min(20)]);
        }
    }

    #[test]
    fn info_in_its_words() {
        let ours = r#"{"kind":"jpeg","width":400,"height":600,"bits":8,"grey":false,"ppi":null,"icc_len":548,"profile":"Display P3","turn":6,"how":"x","pages":1}"#;
        assert_eq!(info(ours), r#"{"width":600,"height":400,"type":"jpeg","space":"srgb","hasAlpha":false,"hasProfile":true,"channels":3,"orientation":6}"#);
        let ours = r#"{"kind":"png","width":4,"height":6,"grey":true,"icc_len":null,"turn":1}"#;
        assert_eq!(info(ours), r#"{"width":4,"height":6,"type":"png","space":"b-w","hasAlpha":false,"hasProfile":false,"channels":1,"orientation":0}"#);
        assert_eq!(info("no json"), "{}");
    }

    #[test]
    fn errors_in_its_words() {
        let told = |code| told(&Fault::new(code, "a \"b\""));
        assert_eq!(told(Code::Unsupported), (406, r#"{"message":"a \"b\"","status":406}"#.into()));
        for (code, status) in [(Code::Damaged, 400), (Code::BadRequest, 400), (Code::Unauthorized, 401), (Code::NoSuchAddress, 404), (Code::BadMethod, 405), (Code::TooManyPixels, 422), (Code::NotAvailable, 501), (Code::Busy, 503)] {
            assert_eq!(told(code).0, status);
        }
    }
}
