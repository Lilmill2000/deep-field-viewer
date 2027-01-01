//! DFV CHANGE (new file): the white level and the brightness of Canon files, for dfv_engine's
//! `raw.rs` (PHASE6_DESIGN 5.2, "Result of F10").
//!
//! The published crate takes the white level of a body from a table (or the largest value the
//! samples can have, for a body the table does not know). Real files differ from both: the level
//! a sensor saturates at depends on the body and on the sensitivity (13583, 15303, 15464, 16383
//! were met), and no file states it. The maker note's own pair (ColorData "normal" and "specular"
//! white) lies 140 to 1300 below it on most bodies, so taking that would cut detail, and a level
//! above the real one leaves blown parts tinted: their channels stop short of white by different
//! amounts once they are balanced.
//!
//! So the data decide. Saturated samples pile up on one value; a file opened under [`measured`]
//! has its sensor data decoded while it is opened, and the white level is that value. Without a
//! pile nothing is blown, and the white level is the file's specular white or the largest sample,
//! whichever is higher. The table stands in for a file that states no white.
//!
//! The table of brightness per model was fitted to the published white levels, so [`exposure`]
//! gives what a decode has to add to stay as bright as before. It also gives a body sold under
//! several names one brightness, and the stop that Highlight Tone Priority took off the exposure.

use super::makernote::ColorData;
use flashraw_core::cancel::{self, CancelToken};
use flashraw_core::*;
use std::cell::RefCell;
use std::sync::{Mutex, PoisonError};

std::thread_local! {
    /// Set while [`measured`] runs on this thread: the token its decodes stop for.
    static MEASURE: RefCell<Option<CancelToken>> = const { RefCell::new(None) };
}

/// Run `open` (it opens a file on this thread) so that a Canon file's sensor data is decoded while
/// it is opened, and its white level is the level that data saturates at. The first decode of the
/// opened file takes the samples from there; nothing is decoded twice. `cancel` stops the decode,
/// and the opening then fails with [`Error::Cancelled`]. Files of other makers open as always.
pub fn measured<R>(cancel: &CancelToken, open: impl FnOnce() -> R) -> R {
    struct Restore(Option<CancelToken>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let before = self.0.take();
            MEASURE.with(|m| *m.borrow_mut() = before);
        }
    }
    let _restore = Restore(MEASURE.with(|m| m.replace(Some(cancel.clone()))));
    open()
}

/// Stops to add to `DecodeOptions::exposure` for a file opened by this crate: the difference of
/// the white levels, the body's one brightness and Highlight Tone Priority. 0 for other makers.
pub fn exposure(meta: &RawMetadata) -> f64 {
    meta.extra(EXPOSURE).and_then(|v| v.parse().ok()).filter(|v: &f64| v.is_finite()).unwrap_or(0.0)
}

const EXPOSURE: &str = "dfv_exposure";

/// Names of one body and the one brightness it gets, by the camera table's name for it: the mean
/// of the values flashraw-camera-db 0.7.0 has for its names, weighted by the files each was
/// measured on. Most of them rest on one file and are 0.1 to 0.8 stops apart for the same camera.
/// The 700D's own value (0.6) is left out: it was measured on a file with Highlight Tone Priority
/// on (raw.pixls.us' only 700D, whose sensor data are a stop darker for it).
const ONE_BODY: &[(&str, f64)] = &[
    ("EOS 1000D", -0.02),
    ("EOS 100D", -0.05),
    ("EOS 1100D", 0.22),
    ("EOS 1200D", 0.02),
    ("EOS 1300D", 0.02),
    ("EOS 2000D", 0.32),
    ("EOS 200D", 0.28),
    ("EOS 250D", 0.66),
    ("EOS 300D", -0.37),
    ("EOS 350D", 0.05),
    ("EOS 4000D", 0.38),
    ("EOS 400D", -0.05),
    ("EOS 450D", -0.15),
    ("EOS 500D", 0.13),
    ("EOS 550D", 0.35),
    ("EOS 600D", 0.08),
    ("EOS 650D", 0.05),
    ("EOS 700D", 0.0),
    ("EOS 750D", 0.0),
    ("EOS 760D", 0.35),
    ("EOS 77D", 0.15),
    ("EOS 800D", 0.38),
    ("EOS 850D", 0.4),
    ("EOS M50", 0.56),
    ("EOS M50 Mark II", 0.05),
];

/// What a file and the tables say about the white level, before any sample is looked at.
pub(super) struct Stated {
    /// White level of the published crate, which the table of brightness was fitted to.
    pub published: u32,
    /// The file's specular white, else the published one.
    pub white: u32,
    /// Saturated samples are looked for from here up: the file's normal white, which no body met
    /// saturates below, else half the range.
    pub floor: u32,
    /// Mean black level (0 when neither the file nor the table states one).
    pub black: f64,
}

impl Stated {
    /// `published`: the published crate's white level; `top`: the largest value a sample can have.
    pub(super) fn new(color: Option<&ColorData>, published: u32, top: u32, black: f64) -> Stated {
        let black = color.map(|c| c.average_black() as f64).filter(|b| *b > 0.0).unwrap_or(black);
        // Only a pair that can be one is taken: the 12-bit 1000D states 14-bit values, some
        // layouts are known from few files, and a damaged file can state anything.
        let pair = color
            .and_then(|c| Some((c.normal_white? as u32, c.specular_white? as u32)))
            .filter(|&(n, s)| n <= s && s <= top && n > top / 2 && n as f64 > 2.0 * black);
        match pair {
            Some((normal, specular)) => Stated { published, white: specular, floor: normal, black },
            None => Stated { published, white: published, floor: top / 2, black },
        }
    }

    /// The samples of an sRAW or mRAW file: the camera has developed them, black is 0 and green
    /// saturates above the 14-bit range. The pair in the file belongs to the sensor's samples.
    pub(super) fn developed() -> Stated {
        Stated { published: 0x3FFF, white: 0x3FFF, floor: 0x2FFF, black: 0.0 }
    }

    /// Stops between the published white level and `white`, for the same sample.
    fn stops(&self, white: u32) -> f64 {
        let (new, old) = (white as f64 - self.black, self.published as f64 - self.black);
        if new > 0.0 && old > 0.0 { (new / old).log2() } else { 0.0 }
    }
}

/// How a decoder of this module reads its samples.
pub(super) type Decode<'a> = Box<dyn Fn(&DecodeContext) -> Result<RawImage> + Send + Sync + 'a>;

/// Set the white level of `info` and the brightness in `meta`. Under [`measured`] the samples are
/// decoded for it, and the returned closure hands them out once before it decodes again.
pub(super) fn settle<'a>(
    meta: &mut RawMetadata,
    info: &mut FrameInfo,
    stated: Stated,
    tone_priority: bool,
    limits: Limits,
    decode: Decode<'a>,
) -> Result<Decode<'a>> {
    let token = MEASURE.with(|m| m.borrow().clone());
    let mut white = stated.white;
    let decode = match token {
        None => decode,
        Some(token) => {
            let profiler = Profiler::new();
            let mut ctx = DecodeContext::new(&profiler);
            ctx.limits = limits;
            ctx.parallel = par::threads() > 1;
            let img = cancel::scope(Some(&token), || {
                cancel::check()?;
                let img = decode(&ctx);
                // An error met after a cancel is the cancel's.
                cancel::check()?;
                img
            })?;
            white = white_of(&img, info.active_area, &stated, info.bits_per_sample, ctx.parallel);
            let kept = Mutex::new(Some(img));
            let again: Decode<'a> = Box::new(move |ctx| {
                let kept = kept.lock().unwrap_or_else(PoisonError::into_inner).take();
                kept.map_or_else(|| decode(ctx), Ok)
            });
            again
        }
    };
    info.white_level = WhiteLevel::uniform(white);
    let make = &meta.canonical_make;
    let one = flashraw_camera_db::find_any(&meta.make, &meta.model)
        .and_then(|c| ONE_BODY.iter().find(|(name, _)| *name == c.canonical_model))
        .map(|(_, ev)| ev - flashraw_camera_db::exposure(make, &meta.canonical_model).map_or(0.0, f64::from));
    let priority = if tone_priority { 1.0 } else { 0.0 };
    meta.set_extra(EXPOSURE, stated.stops(white) + one.unwrap_or(0.0) + priority);
    Ok(decode)
}

/// Neighbouring values a pile may be spread over.
const WIDE: usize = 4;
/// Values below a pile it is compared with.
const BELOW: usize = 64;
/// A pile holds at least this many samples, this many times as many as the values below it, and
/// at most one sample in this many lies above it (defects: 93 of 41,000 on an EOS M3 at ISO 5000).
const LEAST: u64 = 24;
const TIMES: u64 = 8;

/// The white level of `img`: the level its samples pile up at, else the stated one or the largest
/// sample, whichever is higher.
fn white_of(img: &RawImage, area: Rect, stated: &Stated, bits: u8, parallel: bool) -> u32 {
    let from = (stated.floor as usize).saturating_sub(BELOW + WIDE);
    let len = (1usize << bits.clamp(1, 16)).saturating_sub(from).max(1);
    let Some(area) = area.intersect(&Rect::full(img.width, img.height)).filter(|a| !a.is_empty()) else {
        return stated.white;
    };
    let tops = tops(img, area, from, len, parallel);
    let piles: Vec<usize> = tops.iter().filter_map(|t| pile(t, stated.floor as usize - from)).map(|v| v + from).collect();
    if let Some(&highest) = piles.iter().max() {
        // The channels saturate a level or so apart: the lowest, so that all of them reach white.
        // One that piles up far below the others is something else.
        return piles.into_iter().filter(|&v| v * 50 >= highest * 49).min().unwrap_or(highest) as u32;
    }
    let largest = tops.iter().filter_map(|t| t.iter().rposition(|&n| n > 0)).max().map_or(0, |v| v + from);
    stated.white.max(largest as u32)
}

/// How many samples of each channel (the four places of the colour pattern; green alone for a
/// developed picture) have the values from `from` on; values beyond the last count as the last.
fn tops(img: &RawImage, area: Rect, from: usize, len: usize, parallel: bool) -> Vec<Vec<u32>> {
    let (cpp, row_len) = (img.cpp as usize, img.row_len());
    let channels = if cpp == 1 { 4 } else { 1 };
    let (x0, x1) = (area.x as usize, area.right() as usize);
    let samples = img.u16();
    let pieces = if parallel { par::threads().clamp(1, 16) } else { 1 };
    let step = (area.height as usize).div_ceil(pieces).max(1);
    let starts: Vec<usize> = (area.y as usize..area.bottom() as usize).step_by(step).collect();
    let counted = par::map(starts, parallel, |y0| {
        let mut n = vec![vec![0u32; len]; channels];
        for y in y0..(y0 + step).min(area.bottom() as usize) {
            let row = &samples[y * row_len..(y + 1) * row_len];
            if cpp == 1 {
                for (x, &v) in row[x0..x1].iter().enumerate() {
                    if v as usize >= from {
                        n[(y % 2) * 2 + (x0 + x) % 2][(v as usize - from).min(len - 1)] += 1;
                    }
                }
            } else {
                for px in row[x0 * cpp..x1 * cpp].chunks_exact(cpp) {
                    let v = px[1.min(cpp - 1)] as usize;
                    if v >= from {
                        n[0][(v - from).min(len - 1)] += 1;
                    }
                }
            }
        }
        n
    });
    let mut all = vec![vec![0u32; len]; channels];
    for n in counted {
        for (sum, part) in all.iter_mut().zip(n) {
            sum.iter_mut().zip(part).for_each(|(s, p)| *s = s.saturating_add(p));
        }
    }
    all
}

/// The value the samples of one channel pile up at, from `floor` up: the lowest one of the pile.
/// A bright even surface is no pile: noise spreads it over hundreds of values.
fn pile(counts: &[u32], floor: usize) -> Option<usize> {
    let sum = |a: usize, b: usize| counts[a..b].iter().map(|&n| n as u64).sum::<u64>();
    let mut above = 0u64;
    for v in (floor..counts.len()).rev() {
        if counts[v] > 0 {
            let lo = (v + 1).saturating_sub(WIDE);
            let here = sum(lo, v + 1);
            let under = lo.saturating_sub(BELOW);
            // As many as WIDE of the values below hold.
            let usual = sum(under, lo) * WIDE as u64 / (lo - under).max(1) as u64;
            if here >= LEAST && here >= TIMES * usual && above * TIMES <= here {
                let peak = (lo..=v).max_by_key(|&i| counts[i])?;
                let first = (peak + 1).saturating_sub(WIDE);
                return (first..=peak).find(|&i| counts[i] as u64 * TIMES >= counts[peak] as u64);
            }
        }
        above += counts[v] as u64;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 14-bit mosaic of `f(x, y, noise)`, 256 x 256.
    fn mosaic(f: impl Fn(u32, u32, u32) -> u32) -> RawImage {
        let mut img = RawImage::new_u16(256, 256, 1, &Limits::default()).unwrap();
        let mut seed = 1u32;
        for (i, v) in img.u16_mut().iter_mut().enumerate() {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            *v = f(i as u32 % 256, i as u32 / 256, seed >> 16) as u16;
        }
        img
    }

    fn white(img: &RawImage, stated: &Stated) -> u32 {
        let area = Rect::full(img.width, img.height);
        let one = white_of(img, area, stated, 14, false);
        assert_eq!(one, white_of(img, area, stated, 14, true));
        one
    }

    fn stated() -> Stated {
        Stated { published: 12651, white: 12277, floor: 11765, black: 2047.0 }
    }

    #[test]
    fn saturated_samples_decide() {
        // A ramp that saturates at 13583 (13582 at one place of the pattern).
        let img = mosaic(|x, y, n| (2048 + x * 64 + n % 90).min(if (x % 2, y % 2) == (1, 1) { 13582 } else { 13583 }));
        assert_eq!(white(&img, &stated()), 13582);
        // A pile over three values: the lowest of them, so that all of it is white.
        let img = mosaic(|x, _, n| (2048 + x * 64 + n % 90).min(13581 + n % 3));
        assert_eq!(white(&img, &stated()), 13581);
        // Defects above the pile do not count, and nothing is looked for outside the area.
        let mut img = mosaic(|x, _, n| (2048 + x * 64 + n % 90).min(13583));
        img.u16_mut()[1000] = 15900;
        img.u16_mut()[2001] = 14100;
        assert_eq!(white(&img, &stated()), 13583);
        assert_eq!(white_of(&img, Rect::new(0, 0, 100, 256), &stated(), 14, false), 12277);
    }

    #[test]
    fn nothing_saturated_takes_the_file_or_the_largest_sample() {
        let dark = mosaic(|x, _, n| 2048 + x * 8 + n % 90);
        assert_eq!(white(&dark, &stated()), 12277);
        // An even bright surface with noise is not saturated, however many samples it has.
        let sky = mosaic(|_, _, n| 12600 + n % 300);
        assert_eq!(white(&sky, &stated()), 12899);
        // Nor is one whose values the camera has doubled (every other one is missing).
        let doubled = mosaic(|_, _, n| (6300 + n % 150) * 2);
        assert_eq!(white(&doubled, &stated()), 12898);
        assert_eq!(white_of(&dark, Rect::default(), &stated(), 14, false), 12277);
    }

    #[test]
    fn only_a_plausible_pair_is_taken() {
        let color = |n: u16, s: u16| ColorData {
            black: Some([2047; 4]),
            normal_white: Some(n),
            specular_white: Some(s),
            ..ColorData::default()
        };
        let at = |c: Option<&ColorData>| {
            let s = Stated::new(c, 12651, 16383, 0.0);
            (s.white, s.floor, s.black)
        };
        assert_eq!(at(Some(&color(11765, 12277))), (12277, 11765, 2047.0));
        for (n, s) in [(16383, 12277), (300, 500), (0, 0), (15000, 60000)] {
            assert_eq!(at(Some(&color(n, s))), (12651, 8191, 2047.0), "{n} {s}");
        }
        assert_eq!(at(None), (12651, 8191, 0.0));
    }

    #[test]
    fn brightness_follows_the_white_level() {
        let s = stated();
        assert!((s.stops(13583) - (11536.0f64 / 10604.0).log2()).abs() < 1e-9);
        assert_eq!(s.stops(12651), 0.0);
        assert_eq!(s.stops(2000), 0.0);
    }

    #[test]
    fn every_name_of_a_body_is_known_to_the_table() {
        for (name, ev) in ONE_BODY {
            let cam = flashraw_camera_db::all().iter().find(|c| c.canonical_make == "Canon" && c.canonical_model == *name);
            assert!(!cam.unwrap_or_else(|| panic!("{name}")).aliases.is_empty(), "{name}");
            assert!(ev.abs() < 1.0);
        }
    }

    #[test]
    fn the_samples_are_decoded_once_and_a_cancel_stops_it() {
        let runs = std::sync::atomic::AtomicU32::new(0);
        let decode = |_: &DecodeContext| {
            runs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(mosaic(|x, _, n| (2048 + x * 64 + n % 90).min(13583)))
        };
        let open = || {
            let mut meta = RawMetadata::default();
            (meta.make, meta.model) = ("Canon".into(), "Canon EOS 700D".into());
            meta.canonical_make = "Canon".into();
            meta.canonical_model = "EOS 700D".into();
            let mut info = FrameInfo::new(256, 256, 14);
            let decode = settle(&mut meta, &mut info, stated(), true, Limits::default(), Box::new(decode))?;
            let profiler = Profiler::new();
            decode(&DecodeContext::new(&profiler))?;
            Ok::<_, Error>((info.white_level.max(), exposure(&meta)))
        };
        let count = || runs.swap(0, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(open().unwrap().0, 12277);
        assert_eq!(count(), 1);
        let token = CancelToken::new();
        let (white, ev) = measured(&token, open).unwrap();
        assert_eq!((white, count()), (13583, 1));
        // The 700D's 0.6 of the published table becomes 0, and tone priority gives one stop.
        let own = flashraw_camera_db::exposure("Canon", "EOS 700D").unwrap() as f64;
        assert!((ev - (stated().stops(13583) - own + 1.0)).abs() < 1e-6, "{ev}");
        token.cancel();
        assert!(matches!(measured(&token, open), Err(Error::Cancelled)));
        assert_eq!(count(), 0);
        assert_eq!(open().unwrap().0, 12277);
    }
}
