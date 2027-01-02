//! The whole-file JPEG reader (design §5.1, "Whole-file path"): zune-jpeg
//! decodes the file in one go, in the slot of Python's `_plan_vips` /
//! `_load_vips` (imaging.py:1227-1272, 1548-1635), which read JPEGs without
//! restart markers through libvips.
//!
//! - **Plan** ([`plan_whole`]): the header walk of `segments.rs` gives the
//!   frame and the facts libvips gave Python (turn, ICC, ppi). Frames zune
//!   can't match libvips on go to `rare.rs`: 4 components (CMYK/YCCK),
//!   precision other than 8, and every frame type but SOF0, SOF1 and SOF2
//!   (lossless, hierarchical, arithmetic-coded).
//! - **Load** ([`WholeJpeg`]): zune-jpeg in non-strict mode, RGB out, into
//!   one `w*h*3` buffer (the frame itself when the picture is stored
//!   upright). Grey files are decoded to RGB by zune directly. A baseline
//!   file with one scan goes through the two-stage decoder first
//!   (`two_stage.rs`, T16): zune's Huffman decode on the loading thread, the
//!   rest on every core, or both on this thread when there is one worker. A
//!   progressive file that is whole is read by `progressive.rs`, all its
//!   scans together (P6-N3a); once every component's DC is there, its DC look
//!   (an eighth-size picture) is handed to the
//!   load as a coarse look (PHASE4_DESIGN 6.7). A damaged one with subsampled
//!   colour is read by zune's scan decode, then finished by the two-stage
//!   decoder's stage two (`two_stage::decode_progressive`): zune's own
//!   upsampling put noisy pictures up to 46 levels off Python's. Any other file, or one these
//!   do not take or find damaged, is decoded by zune alone, as before. All
//!   are `JPEG via zune-jpeg`.
//! - **Damage** (zune draws missing or broken data grey without an error, so
//!   the engine looks for it itself). When the two-stage decoder takes the
//!   file, stage one's walk of the scan gives the verdict of rule 1 (it
//!   checks each interval as `jpeg_check` does; decision 21, PHASE4_DESIGN
//!   6.6) and rule 2's walk starts where the scan's data ends; only a last
//!   interval that does not end cleanly is left to the check. A progressive
//!   file read by `progressive.rs` is whole and clean. Otherwise the
//!   rules run on a pool task while the other decoders decode:
//!   1. a baseline or extended sequential file whose single scan holds every
//!      component is walked by `dfv_core`'s Huffman check
//!      (`api::jpeg_check`), one interval per restart interval (the whole
//!      scan when there is no DRI); a bad interval gives `DAMAGED_PART`;
//!   2. any file: no `FF D9` after the last scan's data gives `DAMAGED_PART`
//!      (the "Premature end of JPEG file" case);
//!   3. a zune error is `_damaged(said)` (imaging.py:1651-1659), with
//!      `zune-jpeg: ` where Python puts `libvips: `. (When this reader is the
//!      parallel path's fallback, `parallel.rs` first tries `locate_part`.)
//!
//!   Python can also say `DAMAGED_READ` with libjpeg's own words; zune has
//!   none, so every damage found here is `DAMAGED_PART` (design §10.2).

use std::path::Path;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

use crate::budget::Budget;
use crate::error::Error;
use crate::jpeg::huffman::End;
use crate::jpeg::rare;
use crate::jpeg::segments::{read_header, JpegHeader, WalkError};
use crate::mapped::Mapped;
use crate::messages;
use crate::sniff::Kind;
use crate::store::{Header, Plan, RowsDone, Whole};
use crate::text::py_strip;
use crate::work::panic_error;
use crate::BAND;

/// The native `how` for a JPEG read whole (design §7).
pub const HOW: &str = "JPEG via zune-jpeg";

/// The largest side a JPEG can have: zune's limits never bite.
const MAX_SIDE: usize = 65535;

/// `_unreadable("jpeg")`, for a file that zune-jpeg isn't given or doesn't
/// take. (Not final: `rare::plan` reads it, where it is a file of its own.)
fn not_read(why: impl Into<String>) -> Error {
    Error::unreadable(messages::unreadable_kind(Kind::Jpeg.display_name()), [why.into()])
}

/// zune-jpeg's options for the whole file (design §5.1).
pub(crate) fn options() -> DecoderOptions {
    DecoderOptions::new_fast()
        .set_max_width(MAX_SIDE)
        .set_max_height(MAX_SIDE)
        .set_strict_mode(false)
        .jpeg_set_out_colorspace(ColorSpace::RGB)
}

/// zune's words for an error: its `Display` (which is its `Debug`, so a
/// message of its own comes in quotes), without the quotes.
pub(crate) fn zune_words(e: &zune_jpeg::errors::DecodeErrors) -> String {
    let text = e.to_string();
    let text = py_strip(&text);
    let text = text.strip_prefix('"').and_then(|t| t.strip_suffix('"')).unwrap_or(text);
    text.to_string()
}

/// `ImageStore._damaged(why)` (imaging.py:1651-1659): a decoder gave up
/// part-way. Its words, last line first (as `_vips_words` takes them), or
/// "no reason given"; words that say "not supported" make it an Unreadable
/// "variety" error with the words as the reader's (`zune-jpeg: …` where
/// Python has `libvips: …`), anything else is damage.
pub fn damaged(why: &str) -> Error {
    let said = why.lines().map(py_strip).filter(|l| !l.is_empty()).last().unwrap_or("");
    let said = if said.is_empty() { messages::NO_REASON_GIVEN } else { said };
    let lower = said.to_lowercase();
    if messages::NOT_DAMAGE.iter().any(|w| lower.contains(w)) {
        return Error::unreadable(messages::VARIETY_CANT_DECODE, [format!("zune-jpeg: {said}")]);
    }
    Error::damaged(messages::damaged_said(said))
}

/// The planner's whole-file JPEG slot (`_plan_vips` for a JPEG). None for
/// any other kind (Phase 1 has no libvips for GIF, WebP, ...).
pub(crate) fn plan_whole(path: &Path, kind: Kind, budget: Budget) -> Result<Option<(Header, Plan)>, Error> {
    if kind != Kind::Jpeg {
        return Ok(None);
    }
    let (header, data, jpeg) = read(path, budget)?;
    plan_whole_from(header, data, jpeg, Some(budget)).map(Some)
}

/// `plan_whole` on a file already mapped and walked (also a JPEG inside
/// another file: `Store::open_range`). `rare_road`: the budget for the
/// kinds the main path leaves to libjpeg-turbo as Python's readers read a
/// JPEG file (`rare.rs`); None for a JPEG inside a camera RAW, which Python
/// never reads (it reads the RAW with Windows' codecs): those kinds are
/// refused there, and the RAW's sensor data is read.
pub(crate) fn plan_whole_from(
    header: Header,
    data: Arc<Mapped>,
    jpeg: Result<JpegHeader, WalkError>,
    rare_road: Option<Budget>,
) -> Result<(Header, Plan), Error> {
    let jpeg = match (jpeg, rare_road) {
        (Ok(jpeg), _) => jpeg,
        // libjpeg reads what the walk can't, or says why not (`rare.rs`).
        (Err(_), Some(budget)) => return rare::plan(header, data, None, budget),
        (Err(e), None) => return Err(not_read(format!("dfv_engine: {e}"))),
    };
    let apart = scans_apart(&data, &jpeg);
    if let Some(budget) = rare_road {
        if apart || jpeg.frame.as_ref().is_some_and(|f| rare::takes(f.sof, f.precision, f.bands)) {
            return rare::plan(header, data, Some(&jpeg), budget);
        }
    } else if apart {
        return Err(not_read("dfv_engine: a JPEG whose components have scans of their own"));
    }
    let (header, whole) = match prepare(header.clone(), data.clone(), &jpeg) {
        Ok(prepared) => prepared,
        // (Of a kind that zune-jpeg refuses: an Adobe marker it doesn't know, say.)
        Err(e) => match rare_road {
            Some(budget) => return rare::plan(header, data, Some(&jpeg), budget),
            None => return Err(e),
        },
    };
    // A picture stored turned is decoded into a frame of its own first.
    let scratch = if header.turn != 1 { whole.width as u128 * whole.height as u128 * 3 } else { 0 };
    Ok((header, Plan::Whole { decode: Box::new(whole), scratch }))
}

/// The file mapped, and its header walked (the walk's error when it fails).
pub(crate) fn read(path: &Path, budget: Budget) -> Result<(Header, Arc<Mapped>, Result<JpegHeader, WalkError>), Error> {
    let header = Header::new(path, Kind::Jpeg);
    // (Mapped from a drive that can go away too: many threads decode while the others' parts
    // come in, and reading it first took a third longer over a share, P6-S6.)
    let data = Arc::new(Mapped::open(&header.file, budget.ram, "JPEG")?);
    let jpeg = read_header(&data);
    Ok((header, data, jpeg))
}

/// What `_plan_vips` gives for a JPEG: the header filled in from the facts,
/// and the whole-file decoder, after the checks that leave a frame to
/// `rare::plan` (design §5.1). The parallel path keeps it as its fallback.
pub(crate) fn prepare(mut header: Header, data: Arc<Mapped>, jpeg: &JpegHeader) -> Result<(Header, WholeJpeg), Error> {
    let (sw, sh) = check_frame(jpeg)?;
    // What zune makes of the header must agree (an Adobe transform it does
    // not know, say, is refused here rather than half-way through a load).
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(&data[..]), options());
    dec.decode_headers().map_err(|e| not_read(format!("zune-jpeg: {}", zune_words(&e))))?;
    if dec.dimensions() != Some((sw as usize, sh as usize)) {
        return Err(not_read(format!(
            "zune-jpeg: a {} x {} picture where the frame header says {sw} x {sh}",
            dec.dimensions().map_or(0, |d| d.0),
            dec.dimensions().map_or(0, |d| d.1)
        )));
    }
    drop(dec);
    let frame = jpeg.frame.as_ref().expect("checked");
    let facts = &jpeg.facts;
    let (w, h) = jpeg.upright_size().expect("checked");
    header.width = w;
    header.height = h;
    header.turn = facts.turn;
    header.icc = facts.icc.as_deref().map(crate::room::profile);
    header.ppi = facts.ppi;
    header.bits = 8;
    header.grey = frame.bands == 1;
    header.how = HOW.to_string();
    header.band_h = BAND;
    header.streamable = true;
    let whole = WholeJpeg::new(data, jpeg);
    Ok((header, whole))
}

/// zune's decode of a whole JPEG as stored (no turn): its width, height and
/// `w*h*3` bytes of RGB, with the options of this path. For tests that hold
/// other decodes against it.
pub fn decode_stored(data: &[u8]) -> Result<(u32, u32, Vec<u8>), Error> {
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(data), options());
    dec.decode_headers().map_err(|e| damaged(&zune_words(&e)))?;
    let (w, h) = dec.dimensions().ok_or_else(|| Error::internal(messages::JPEG_RUN_WRONG_SIZE))?;
    let mut out = vec![0u8; dec.output_buffer_size().unwrap_or(w * h * 3)];
    if out.len() != w * h * 3 {
        return Err(Error::internal(messages::JPEG_RUN_WRONG_SIZE));
    }
    dec.decode_into(&mut out).map_err(|e| damaged(&zune_words(&e)))?;
    Ok((w as u32, h as u32, out))
}

/// The frame's stored size, or the error for a frame this path doesn't read
/// (design §5.1).
fn check_frame(jpeg: &JpegHeader) -> Result<(u32, u32), Error> {
    let Some(f) = jpeg.frame.as_ref() else {
        return Err(not_read("dfv_engine: no frame header before the scan"));
    };
    if !matches!(f.sof, 0xC0..=0xC2) {
        return Err(not_read(format!("dfv_engine: SOF{} frame", f.sof - 0xC0)));
    }
    if f.precision != 8 {
        return Err(not_read(format!("dfv_engine: {}-bit samples", f.precision)));
    }
    if f.bands != 1 && f.bands != 3 {
        return Err(not_read(format!("dfv_engine: {} components", f.bands)));
    }
    if f.width == 0 || f.height == 0 {
        return Err(not_read("dfv_engine: no width or height in the frame header"));
    }
    Ok((f.width, f.height))
}

/// A JPEG decoded whole by zune-jpeg, and what the damage check needs.
pub struct WholeJpeg {
    data: Arc<Mapped>,
    width: u32,
    height: u32,
    /// Where the first scan's data starts.
    scan: usize,
    /// What the check needs, when rule 1 applies to the frame and first
    /// scan header (one scan with every component is still to be seen).
    check: Option<Check>,
    /// The coefficients held at once: of a progressive JPEG all of them, until
    /// its last scan (6 bytes a pixel, 3 where the colours are halved both
    /// ways); of any other those of the bands between the two stages.
    coefficients: u64,
}

/// The Huffman check's arguments (rule 1), less the scan's end.
#[derive(Clone, Copy, Debug)]
struct Check {
    /// Where the first scan's data starts (`head` is everything before it).
    scan: usize,
    /// MCUs to an interval: the DRI's, or all of them (one interval).
    restart: u64,
    mcus: u64,
}

impl WholeJpeg {
    fn new(data: Arc<Mapped>, jpeg: &JpegHeader) -> WholeJpeg {
        let f = jpeg.frame.as_ref().expect("checked");
        let check = check_args(&data[..], jpeg);
        let most = |of: fn(&(u8, u8)) -> u8| f.sampling.iter().map(of).max().unwrap_or(1).max(1) as u32;
        let mcu_h = 8 * most(|s| s.1);
        let mut down = f.height.div_ceil(mcu_h);
        if f.sof != 0xC2 {
            let slots = crate::jpeg::two_stage::slots_for(crate::budget::usable_cpus()) as u32;
            down = down.min((crate::jpeg::two_stage::BAND_H as u32).div_ceil(mcu_h) * slots);
        }
        let blocks = f.sampling.iter().map(|&(h, v)| h as u64 * v as u64).sum::<u64>();
        let coefficients = f.width.div_ceil(8 * most(|s| s.0)) as u64 * down as u64 * blocks * 64 * 2;
        WholeJpeg { data, width: f.width, height: f.height, scan: jpeg.scan, check, coefficients }
    }

    /// Whether the damage rules find the file damaged (rules 1 and 2).
    fn damage_found(&self) -> bool {
        damage_in(&self.data[..], self.scan, self.check)
    }

    /// The two-stage decoder into `out` (`w*h*3` bytes, packed), its stages one
    /// after the other on this thread when there is no other worker or CPU:
    /// Some(how stage one's walk ended) when it took the
    /// file and `out` holds the picture. It tells `rows` as its bands land;
    /// when it then gives the file up, `rows.again()` comes before another
    /// decoder draws the picture over.
    #[inline(never)]
    fn decode_two_stages(
        &self,
        out: &mut [u8],
        cancel: &AtomicI32,
        workers: usize,
        rows: &dyn RowsDone,
    ) -> Result<Option<End>, Error> {
        let cpus = crate::budget::usable_cpus();
        let done = |upto| rows.rows_done(upto as u32);
        if workers <= 1 || cpus == Some(1) {
            let end = crate::jpeg::two_stage::decode_on_this_thread(&self.data[..], self.width, self.height, out, cancel, &done)?;
            if end.is_none() {
                rows.again();
            }
            return Ok(end);
        }
        let end = crate::jpeg::two_stage::decode_into_ended(
            &self.data[..],
            self.width,
            self.height,
            out,
            cancel,
            crate::jpeg::two_stage::BAND_H,
            // The ring by the CPUs this process may use (P4-6).
            crate::jpeg::two_stage::slots_for(cpus),
            // Stage two on the load's workers, also on 2 CPUs (PHASE4_DESIGN
            // 5.3, MEASURE, P4-7): in the small-PC profile (2 CPUs, stage one
            // on the loading thread beside them) 2 workers decode photo.jpg in
            // 39.6 ms against 63.3 with 1, camera.jpg 49.1 / 61.6, large.jpg
            // 123.5 / 154.0 (medians of 21, `measure_stage_two_workers`); 3
            // gain nothing more (38.7, 48.9, 120.8).
            workers,
            &done,
        )?;
        if end.is_none() {
            rows.again();
        }
        Ok(end)
    }

    /// A whole progressive file into `out`, all its scans read together
    /// (`progressive.rs`); false for any other. A look at it comes first, and
    /// its rows are told as they land (`rows.again()` if it is given up then).
    fn decode_scans(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<bool, Error> {
        let workers = if crate::budget::usable_cpus() == Some(1) { 1 } else { workers };
        let (look, done) = (|c| rows.coarse(c), |upto| rows.rows_done(upto as u32));
        let taken = crate::jpeg::progressive::decode(&self.data[..], self.width, self.height, out, cancel, workers, &look, &done)?;
        if !taken {
            rows.again();
        }
        Ok(taken)
    }

    /// The whole file into `out` by the other decoders: a progressive file
    /// with subsampled colour by zune's coefficients and libjpeg's upsampling
    /// (zune's own is up to 46 levels off it), its DC look given to `rows`
    /// first (PHASE4_DESIGN 6.7); anything else by zune alone.
    #[inline(never)]
    fn decode_rest(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<(), Error> {
        let look = |c| rows.coarse(c);
        if crate::jpeg::two_stage::decode_progressive_looking(&self.data[..], self.width, self.height, out, cancel, workers, &look)? {
            return Ok(());
        }
        self.decode_zune(out, cancel)
    }

    /// The file, and the picture's size as stored.
    pub(crate) fn file(&self) -> (&[u8], (u32, u32)) {
        (&self.data[..], (self.width, self.height))
    }

    /// The picture's rows given on as they are made, and not held
    /// (`two_stage::decode_giving`, whose `each` and `None` these are): how far the file is
    /// read is told to `read`, as a share of it. Gives the warning, if any.
    pub(crate) fn give(
        &self,
        cancel: &AtomicI32,
        workers: usize,
        each: &(dyn Fn(usize, &mut crate::jpeg::two_stage::Give) -> Result<(), Error> + Sync),
        read: &(dyn Fn(f64) + Sync),
    ) -> Result<Option<Option<String>>, Error> {
        let (cpus, gone) = (crate::budget::usable_cpus(), std::sync::atomic::AtomicUsize::new(0));
        let workers = if cpus == Some(1) { 1 } else { workers };
        let slots = crate::jpeg::two_stage::slots_for(cpus);
        let done = |at: usize| {
            // (What was read stays in the system's memory, but isn't counted as this program's.)
            let from = gone.swap(at, Ordering::Relaxed);
            self.data.release(from, at.saturating_sub(from));
            read(at as f64 / self.data.len() as f64);
        };
        let Some(end) = crate::jpeg::two_stage::decode_giving(&self.data[..], self.width, self.height, cancel, slots, workers, each, &done)? else {
            return Ok(None);
        };
        let damaged = crate::jpeg::damage_check() && self.damage_from(&end).unwrap_or_else(|| self.damage_found());
        Ok(Some(damaged.then(|| messages::DAMAGED_PART.to_string())))
    }

    /// Rules 1 and 2 from how stage one's walk ended (decision 21), without
    /// walking the scan again: the end walk from the end of the scan's data
    /// (the scans and markers after it), and stage one's verdict on the
    /// Huffman data. None when stage one's walk can't settle it (its last
    /// interval did not end cleanly, or what it walked is not what rule 1's
    /// check would walk): the separate check decides.
    fn damage_from(&self, end: &End) -> Option<bool> {
        damage_from_end(&self.data[..], self.check, end)
    }

    /// zune's decode of the whole file into `out` (`w*h*3` bytes, packed),
    /// or until the load is cancelled (asked for each row of blocks).
    fn decode_zune(&self, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
        let mut dec = JpegDecoder::new_with_options(ZCursor::new(&self.data[..]), options());
        dec.decode_headers().map_err(|e| damaged(&zune_words(&e)))?;
        if dec.dimensions() != Some((self.width as usize, self.height as usize))
            || dec.output_buffer_size() != Some(out.len())
        {
            return Err(Error::internal(messages::JPEG_RUN_WRONG_SIZE));
        }
        let stop = || cancel.load(Ordering::Relaxed) != 0;
        let done = dec.dfv_decode_into_unless(out, &stop);
        if stop() {
            return Err(Error::cancelled());
        }
        done.map_err(|e| damaged(&zune_words(&e)))
    }
}

/// `RowsDone` that is told nothing (`Whole::decode`).
struct NoMarks;

impl RowsDone for NoMarks {
    fn rows_done(&self, _upto: u32) {}
    fn again(&self) {}
}

impl Whole for WholeJpeg {
    fn spreads(&self) -> bool {
        true
    }

    fn jpeg(&self) -> Option<&WholeJpeg> {
        Some(self)
    }

    fn holds(&self) -> u64 {
        self.coefficients
    }

    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        self.decode_marking(out, cancel, workers, &NoMarks)
    }

    fn decode_marking(
        &self,
        out: &mut [u8],
        cancel: &AtomicI32,
        workers: usize,
        rows: &dyn RowsDone,
    ) -> Result<Option<String>, Error> {
        if cancel.load(Ordering::Acquire) != 0 {
            return Err(Error::cancelled());
        }
        let check = crate::jpeg::damage_check();
        let guarded = |f: &mut dyn FnMut() -> Result<(), Error>| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|p| Err(panic_error(p)))
        };
        let found = || std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.damage_found())).unwrap_or(false);
        // The two stages first, alone: when they take the file, stage one's
        // walk of the scan gives the damage verdict (PHASE4_DESIGN 6.6,
        // decision 21), and no second Huffman walk runs beside the decode.
        let mut ended = None;
        guarded(&mut || {
            ended = self.decode_two_stages(out, cancel, workers, rows)?;
            Ok(())
        })?;
        // A whole progressive file, its scans side by side (P6-N3a). What this
        // takes is clean, to its end marker.
        let mut scans = false;
        if ended.is_none() {
            guarded(&mut || {
                scans = self.decode_scans(out, cancel, workers, rows)?;
                Ok(())
            })?;
        }
        let damaged_found = match ended {
            _ if scans => false,
            Some(end) => {
                // (The separate check only when stage one's walk can't settle it.)
                check && self.damage_from(&end).unwrap_or_else(found)
            }
            None => {
                // Stage one did not run (a damaged progressive file, more than
                // one scan, a file the two stages refuse): the check runs on
                // a pool thread while the other decoders decode on this one
                // (the loading thread, never a pool task: design §4.5).
                let mut damaged_found = false;
                let mut decoded = Ok(());
                let mut rest = || self.decode_rest(out, cancel, workers, rows);
                if check {
                    dfv_core::api::pool_for(1).in_place_scope(|s| {
                        s.spawn(|_| damaged_found = found());
                        decoded = guarded(&mut rest);
                    });
                } else {
                    decoded = guarded(&mut rest);
                }
                decoded?;
                damaged_found
            }
        };
        if cancel.load(Ordering::Acquire) != 0 {
            return Err(Error::cancelled());
        }
        Ok(damaged_found.then(|| messages::DAMAGED_PART.to_string()))
    }
}

/// Whether the damage rules find `data` damaged (rules 1 and 2): the end
/// walk from the first scan's data at `scan`, then the Huffman check.
fn damage_in(data: &[u8], scan: usize, check: Option<Check>) -> bool {
    let walk = walk_scans(data, scan);
    if !walk.eoi {
        return true; // rule 2: the file ends before its end marker
    }
    match check {
        // Rule 1: one scan, and it holds every component.
        Some(c) if walk.scans == 1 => {
            let body = &data[c.scan..walk.first_end];
            // An Err (a header the check can't read) counts as "not damaged".
            matches!(dfv_core::api::jpeg_check(&data[..c.scan], body, c.restart as usize, c.mcus), Ok(n) if n > 0)
        }
        _ => false,
    }
}

/// Rules 1 and 2 from how stage one's walk of the first scan ended
/// (PHASE4_DESIGN 6.6, decision 21). Stage one decodes only clean data, and
/// checks each interval's end as `jpeg_check` does, so when it took the file
/// every interval but the last is one the check passes; `end.clean` says the
/// last ended as the check wants too. Then the check would count 0 damaged
/// intervals, and only the end walk is left, from where the scan's data ends
/// (`end.at`: the bytes before it are entropy data, restart markers and
/// stuffing, which the end walk steps over anyway).
///
/// None (the separate check decides) when the last interval did not end
/// cleanly, or when what stage one walked is not what rule 1's check would
/// walk (its MCU count, interval or scan start differ from `check`'s).
fn damage_from_end(data: &[u8], check: Option<Check>, end: &End) -> Option<bool> {
    if !end.clean || end.at > data.len() {
        return None;
    }
    let walk = walk_scans(data, end.at);
    if !walk.eoi {
        return Some(true); // rule 2: the file ends before its end marker
    }
    match check {
        // Rule 1 applies: stage one's walk is its check.
        Some(c) if walk.scans == 1 => {
            (c.scan == end.start && c.mcus == end.mcus && c.restart == end.restart).then_some(false)
        }
        // More than one scan: rule 1 does not apply.
        Some(_) => Some(false),
        // Rule 1's check is not for this frame, yet stage one took it: the check decides.
        None => None,
    }
}

/// Whether the rules find nothing wrong with `data`, whose one scan stage one has read
/// to `end`, without another walk of it.
pub(crate) fn sound(data: &[u8], jpeg: &JpegHeader, end: &End) -> bool {
    damage_from_end(data, check_args(data, jpeg), end) == Some(false)
}

/// The damage verdict a load of `data` gives (rules 1 and 2), and whether
/// stage one's walk settled it (decision 21) rather than the separate check:
/// the load's own code, for the test that holds the two verdicts against
/// each other. None when the file is not one this path reads, or the two
/// stages do not take it (the separate check is then the load's).
pub fn verdict_from_stage_one(data: &[u8]) -> Option<(bool, bool)> {
    let jpeg = read_header(data).ok()?;
    let (w, h) = check_frame(&jpeg).ok()?;
    let check = check_args(data, &jpeg);
    let mut out = vec![0u8; w as usize * h as usize * 3];
    let never = AtomicI32::new(0);
    let end = crate::jpeg::two_stage::decode_into_ended(
        data,
        w,
        h,
        &mut out,
        &never,
        crate::jpeg::two_stage::BAND_H,
        crate::jpeg::two_stage::SLOTS,
        2,
        &|_| {},
    )
    .ok()??;
    Some(match damage_from_end(data, check, &end) {
        Some(d) => (d, true),
        None => (damage_in(data, jpeg.scan, check), false),
    })
}

/// The damage check of this path alone, on the calling thread, without a
/// decode: true when rules 1 and 2 find the file damaged. None when the
/// file is not one this path reads (its header walk fails, or the frame is
/// of another kind). For `engine_bench`, which times it (design §8, T12).
pub fn damage_check_only(data: &[u8]) -> Option<bool> {
    let jpeg = read_header(data).ok()?;
    check_frame(&jpeg).ok()?;
    let check = check_args(data, &jpeg);
    Some(damage_in(data, jpeg.scan, check))
}

/// Rule 1's count alone: how many restart intervals `jpeg_check` finds
/// damaged in the first scan. None when rule 1 does not apply (more than one
/// scan, a frame or scan it is not for) or the check can't read the header.
/// For the test of decision 21 (stage one's verdict against the check's).
pub fn check_count(data: &[u8]) -> Option<u32> {
    let jpeg = read_header(data).ok()?;
    check_frame(&jpeg).ok()?;
    let c = check_args(data, &jpeg)?;
    let walk = walk_scans(data, jpeg.scan);
    if walk.scans != 1 {
        return None;
    }
    dfv_core::api::jpeg_check(&data[..c.scan], &data[c.scan..walk.first_end], c.restart as usize, c.mcus).ok()
}

/// What rule 1's check needs, when it applies to the frame and first scan
/// header (one scan with every component is still to be seen).
fn check_args(data: &[u8], jpeg: &JpegHeader) -> Option<Check> {
    let f = jpeg.frame.as_ref()?;
    let sequential = matches!(f.sof, 0xC0 | 0xC1);
    // The first scan's header: how many components it holds.
    let scan_bands = sos_components(data, jpeg.scan);
    (sequential && scan_bands == Some(f.bands)).then(|| {
        let mcus = mcu_count(f.width, f.height, &f.sampling, f.bands);
        let restart = match jpeg.restart {
            Some(r) if r > 0 => r as u64,
            _ => mcus,
        };
        Check { scan: jpeg.scan, restart: restart.max(1), mcus }
    })
}

/// A sequential picture with subsampled colours whose components come in
/// scans of their own: zune-jpeg gives wrong pixels for it, without an error
/// (up to 255 levels, found 2026-12-21), so libjpeg reads it.
fn scans_apart(data: &[u8], jpeg: &JpegHeader) -> bool {
    jpeg.frame.as_ref().is_some_and(|f| {
        matches!(f.sof, 0xC0 | 0xC1)
            && f.bands > 1
            && f.sampling.iter().any(|&s| s != (1, 1))
            && sos_components(data, jpeg.scan).is_some_and(|n| n != f.bands)
    })
}

/// MCUs in a scan holding every component: one 8 x 8 block each for a lone
/// component (never interleaved), else `ceil(w / 8hmax) * ceil(h / 8vmax)`.
pub(crate) fn mcu_count(width: u32, height: u32, sampling: &[(u8, u8)], bands: u8) -> u64 {
    let (hmax, vmax) = if bands == 1 {
        (1, 1)
    } else {
        let h = sampling.iter().map(|s| s.0).max().unwrap_or(1).max(1);
        let v = sampling.iter().map(|s| s.1).max().unwrap_or(1).max(1);
        (h as u64, v as u64)
    };
    (width as u64).div_ceil(8 * hmax) * (height as u64).div_ceil(8 * vmax)
}

/// The component count of the scan header that ends at `scan` (the first
/// scan's data start), found by walking the header again.
fn sos_components(data: &[u8], scan: usize) -> Option<u8> {
    let segs = crate::jpeg::segments::segments(&data[..scan.min(data.len())]).ok()?;
    let sos = segs.last().filter(|s| s.marker == 0xDA && s.end == scan)?;
    data.get(sos.start).copied()
}

/// What follows the first scan's data, to the end of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanWalk {
    /// Where the first marker after the first scan's data is (or the file's
    /// end): its data is `scan .. first_end`.
    pub first_end: usize,
    /// That marker (None: the file ends in the data).
    pub first_marker: Option<u8>,
    /// Scans seen (SOS segments, counting the first).
    pub scans: u32,
    /// `FF D9` after the last scan's data.
    pub eoi: bool,
    /// One past it, or the file's end.
    pub end: usize,
}

/// Walk from the first scan's data (`start`) to the end marker: entropy
/// data (stepping over `FF 00`, the restart markers `FF D0`-`FF D7` and fill
/// bytes `FF FF`), and between scans every length-bearing segment (DHT, DQT,
/// DRI, SOS, APPn, COM, ...). A segment that runs past the end, or a
/// marker cut in half, means the end marker is missing.
pub fn walk_scans(data: &[u8], start: usize) -> ScanWalk {
    let mut out = ScanWalk { first_end: data.len(), first_marker: None, scans: 1, eoi: false, end: data.len() };
    let mut first = true;
    let mut i = start.min(data.len());
    while let Some(n) = data[i..].iter().position(|&b| b == 0xFF) {
        let p = i + n;
        let Some(&m) = data.get(p + 1) else { break };
        match m {
            0x00 | 0xD0..=0xD7 => {
                i = p + 2;
                continue;
            }
            0xFF => {
                i = p + 1;
                continue;
            }
            _ => {}
        }
        if first {
            first = false;
            out.first_end = p;
            out.first_marker = Some(m);
        }
        match m {
            0xD9 => {
                out.eoi = true;
                out.end = p + 2;
                break;
            }
            0x01 | 0xD8 => i = p + 2, // markers that stand alone
            _ => {
                let (Some(&a), Some(&b)) = (data.get(p + 2), data.get(p + 3)) else { break };
                let length = (a as usize) << 8 | b as usize;
                if length < 2 || p + 2 + length > data.len() {
                    break;
                }
                if m == 0xDA {
                    out.scans += 1;
                }
                i = p + 2 + length;
            }
        }
    }
    if first {
        out.first_end = data.len();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorKind;

    #[test]
    fn walk_finds_the_end_marker() {
        // Scan data with stuffing, restart markers and fill bytes, then EOI.
        let f = b"\x12\xff\x00\x34\xff\xd0\x56\xff\xff\xd1\x78\xff\xd9";
        let w = walk_scans(f, 0);
        assert_eq!(w, ScanWalk { first_end: 11, first_marker: Some(0xD9), scans: 1, eoi: true, end: 13 });
        assert_eq!(walk_scans(&[&f[..], b"\0\xff\xd8\xff\xd9"].concat(), 0), w);
        // Cut short: in the data, or in half a marker.
        assert_eq!(walk_scans(b"\x12\x34\x56", 0), ScanWalk { first_end: 3, first_marker: None, scans: 1, eoi: false, end: 3 });
        assert_eq!(walk_scans(b"\x12\x34\xff", 0), ScanWalk { first_end: 3, first_marker: None, scans: 1, eoi: false, end: 3 });
        assert!(!walk_scans(b"\x12\xff\x00", 0).eoi);
        // Progressive: a DHT, then another scan, then EOI.
        let f = b"\x11\xff\xc4\x00\x04\xaa\xbb\xff\xda\x00\x03\x01\x22\xff\x00\xff\xd9";
        let w = walk_scans(f, 0);
        assert_eq!((w.first_end, w.first_marker, w.scans, w.eoi), (1, Some(0xC4), 2, true));
        // A segment that runs past the end: no end marker.
        assert!(!walk_scans(b"\x11\xff\xc4\x00\x09\xaa", 0).eoi);
        // `FF D9` inside a segment does not count.
        assert!(!walk_scans(b"\x11\xff\xfe\x00\x06\xff\xd9\x00\x00", 0).eoi);
        // Starting past the end.
        assert!(!walk_scans(b"\xff\xd9", 5).eoi);
    }

    #[test]
    fn damaged_as_python() {
        let e = damaged("Error decoding huffman values: bad code");
        assert_eq!(e.kind, ErrorKind::Damaged);
        assert_eq!(e.reason, messages::damaged_said("Error decoding huffman values: bad code"));
        assert!(e.reason.ends_with("\n(What the reader said: Error decoding huffman values: bad code)"));
        let e = damaged("  \n ");
        assert_eq!(e.reason, messages::damaged_said("no reason given"));
        // The last line is the one said.
        assert_eq!(damaged("first\nlast one\n").reason, messages::damaged_said("last one"));
        for words in ["Unsupported marker", "progressive arithmetic not supported", "codec not built in"] {
            let e = damaged(words);
            assert_eq!(e.kind, ErrorKind::Unreadable, "{words}");
            assert_eq!(e.reason, messages::VARIETY_CANT_DECODE);
            assert_eq!(e.said, vec![format!("zune-jpeg: {words}")]);
        }
    }

    #[test]
    fn zune_words_lose_their_quotes() {
        let e = zune_jpeg::errors::DecodeErrors::Format("Unknown Adobe colorspace 5".into());
        assert_eq!(zune_words(&e), "Unknown Adobe colorspace 5");
        let e = zune_jpeg::errors::DecodeErrors::ExhaustedData;
        assert_eq!(zune_words(&e), "Exhausted data in the image");
    }

    #[test]
    fn mcus() {
        assert_eq!(mcu_count(419, 301, &[(1, 1)], 1), 53 * 38);
        assert_eq!(mcu_count(419, 301, &[(2, 2)], 1), 53 * 38); // a lone component is 8 x 8
        assert_eq!(mcu_count(419, 301, &[(1, 1), (1, 1), (1, 1)], 3), 53 * 38);
        assert_eq!(mcu_count(419, 301, &[(2, 1), (1, 1), (1, 1)], 3), 27 * 38);
        assert_eq!(mcu_count(419, 301, &[(2, 2), (1, 1), (1, 1)], 3), 27 * 19);
    }
}
