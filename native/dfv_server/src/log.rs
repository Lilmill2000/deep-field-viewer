//! The log: a line for each request, on the error output, without file names and without
//! what the address asked (ENGINE_DESIGN 5.1).

use std::io::Write;

/// One line. (Nobody there to read it is no reason to end.)
pub fn line(text: &str) {
    let _ = writeln!(std::io::stderr().lock(), "{text}");
}

/// What a request came to.
pub struct Request<'a> {
    pub number: u64,
    /// One of ours: never what was sent as the address.
    pub route: &'a str,
    /// The MIME type of the answer, or the code of the error.
    pub kind: &'a str,
    /// Bytes of the body that came, and of the one that went.
    pub came: u64,
    pub went: u64,
    pub ms: f64,
    /// None: the client was gone.
    pub status: Option<u16>,
}

impl Request<'_> {
    pub fn log(&self) {
        let status = self.status.map_or("gone".into(), |status| status.to_string());
        line(&format!("{} {} {} {} B in, {} B out, {:.1} ms, {status}", self.number, self.route, self.kind, self.came, self.went, self.ms));
    }
}
