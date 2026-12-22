//! An HEVC decoder of this program's own, for the systems that bring none:
//! item F11 fills this in, or takes it out (PHASE6_DESIGN 5.1 and 8.3: the
//! patent question comes first). `heic.rs` drives it as it drives `mf.rs`,
//! whose functions these are; `heif.rs` says where it stands.

use super::heif::{Failed, Take};

/// F11 turns this on; until then `heif::plan` never asks for a decoder.
pub const READY: bool = false;

/// `work` with a session: the decoder, ready to be used from the threads of the pool.
pub fn with_session(work: impl FnOnce(&Session) + Send) -> Result<(), Failed> {
    let _ = work;
    Err(Failed::NotPorted("this version has no HEVC decoder of its own".to_string()))
}

/// What the decoders share. (There is none yet.)
pub enum Session {}

impl Session {
    /// A new decoder for pictures of `width` x `height`, with `threads`
    /// threads of its own (0: as many as it likes).
    ///
    /// # Safety
    /// That of `mf.rs`: on a thread of the session.
    pub unsafe fn decoder(&self, _width: u32, _height: u32, _threads: u32) -> Result<Decoder, Failed> {
        match *self {}
    }
}

/// One decoder.
pub enum Decoder {}

impl Decoder {
    /// One coded picture, in `parts` with start codes; `take` gets every
    /// picture that is ready.
    ///
    /// # Safety
    /// As [`Session::decoder`].
    pub unsafe fn give(&mut self, _parts: &[&[u8]], _take: &mut Take) -> Result<(), Failed> {
        match *self {}
    }

    /// No more pictures come: hand out those still inside.
    ///
    /// # Safety
    /// As [`Session::decoder`].
    pub unsafe fn finish(&mut self, _take: &mut Take) -> Result<(), Failed> {
        match *self {}
    }
}
