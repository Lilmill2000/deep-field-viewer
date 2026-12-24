//! The planners, in Python's order, and the choice of the error when every
//! one fails (design §4.6; imaging.py:760-812).
//!
//! Phase 1's order, with the slots still to come marked:
//! 1. `plan_tiff`: `tiff::plan_tiff`
//! 2. `plan_png_slabs`: `png::plan_png_slabs`
//! 3. `plan_fits`: `fits::plan_fits`
//! 4. `plan_jpeg_parallel`: `jpeg::parallel::plan_parallel`
//! 5. `plan_any_png`: `png::plan_any_png`
//! 6. `plan_jpeg_whole`, in the slot of `_plan_vips` (the reader of JPEGs
//!    without restart markers): `jpeg::whole::plan_whole`
//! 7. GIF and WebP as libvips reads them: `small::vips::plan_vips`; SVG: `svg::plan`
//! 8. the array readers: `small::plan_array`, `avif::plan`, the PNG module for APNG and
//!    `rare::plan` (run first for their kinds, as in Python; the kinds not
//!    ported yet give needs_fallback). The kinds this version drops
//!    (PHASE5_DESIGN 4.10) get the dropped-kind message before any of these.

use std::path::Path;

use crate::avif;
use crate::big;
use crate::budget::Budget;
use crate::error::{Error, ErrorKind};
use crate::fits;
use crate::jpeg;
use crate::messages;
use crate::png;
use crate::rare;
use crate::small;
use crate::sniff::Kind;
use crate::store::{holding, Header, Plan};
use crate::svg;
use crate::tiff;

/// What a planner gives: the header it read and how the rows are read.
pub(crate) type Planned = (Header, Plan);

/// One planner: `Ok(None)` when it does not apply to the file.
pub(crate) type Planner<'a> = Box<dyn FnOnce() -> Result<Option<Planned>, Error> + 'a>;

/// Kinds Python reads with its array readers before any planner: those in
/// `formats.READERS` that are not in `_VIPS_KINDS` and not `tiff`
/// (imaging.py:766-769; formats.py:1258-1268). Those readers come in
/// 1.6/1.7; until then these kinds get `needs_fallback` without a planner
/// run (so `plan_tiff` never shows a camera RAW's small preview as the photo).
pub fn array_first(kind: Kind) -> bool {
    !matches!(kind, Kind::Png | Kind::Jpeg | Kind::Gif | Kind::Webp | Kind::Tiff | Kind::Fits | Kind::Svg)
}

/// The error when no planner applied and none failed: `_unreadable(kind)`,
/// left for the fallback readers of 1.7 (design §4.3, §4.6, Appendix B.4).
pub(crate) fn nothing_applied(kind: Option<Kind>) -> Error {
    let reason = match kind {
        None | Some(Kind::RawMaybe) => messages::NOT_A_PICTURE.to_string(),
        Some(k) => messages::unreadable_kind(k.display_name()),
    };
    Error::unreadable(reason, Vec::<String>::new()).fallback()
}

/// Run the planners for a file of `kind` (what `identify` said).
///
/// A picture that may be held reduced and is too big to be held whole is read a
/// few rows at a time, where `big` does that for its kind.
pub(crate) fn plan(path: &Path, kind: Option<Kind>, budget: Budget) -> Result<Planned, Error> {
    let Some(kind) = kind else { return Err(nothing_applied(None)) };
    if !holding() {
        return plan_whole(path, kind, budget);
    }
    if let Some(planned) = big::plan(path, kind, budget, false)? {
        return Ok(planned);
    }
    match plan_whole(path, kind, budget) {
        // (Its reader needs more than the picture itself: what it reads isn't
        // RGB of 8 bits.)
        Err(e) if e.kind == ErrorKind::TooBig => big::plan(path, kind, budget, true)?.ok_or(e),
        planned => planned,
    }
}

/// The planners, for a file of `kind`.
fn plan_whole(path: &Path, kind: Kind, budget: Budget) -> Result<Planned, Error> {
    if kind.dropped() {
        // A kind this version does not read (PHASE5_DESIGN 4.10): said so,
        // before any reader is tried.
        return Err(rare::dropped_kind(kind));
    }
    if array_first(kind) {
        // Python's array readers come first for these (imaging.py:766-769).
        // Where the port reads the kind, its picture or its refusal stands:
        // a refusal is needs_fallback, as Python would go on to Pillow and
        // libvips.
        if small::reads(kind) {
            if let Some(planned) = small::plan_array(path, kind, budget)? {
                return Ok(planned);
            }
        }
        if kind == Kind::Avif {
            return avif::plan(path, budget);
        }
        if kind == Kind::Apng {
            // imagecodecs' first picture is the PNG module's (P5-8)
            if let Some(planned) = png::plan_any_png(path, kind, budget)? {
                return Ok(planned);
            }
        }
        if let Some(planned) = rare::plan(path, kind, budget)? {
            return Ok(planned);
        }
        return Err(nothing_applied(Some(kind)));
    }
    let planners: Vec<Planner<'_>> = vec![
        Box::new(move || tiff::plan_tiff(path, kind, budget)),
        Box::new(move || png::plan_png_slabs(path, kind, budget)),
        Box::new(move || fits::plan_fits(path, kind, budget)),
        Box::new(move || jpeg::parallel::plan_parallel(path, kind, budget)),
        Box::new(move || png::plan_any_png(path, kind, budget)),
        Box::new(move || jpeg::whole::plan_whole(path, kind, budget)),
        Box::new(move || small::vips::plan_vips(path, kind, budget)),
        Box::new(move || svg::plan(path, kind, budget)),
    ];
    run(kind, planners)
}

/// The planners' loop (imaging.py:776-787): the first plan wins; Memory and
/// Damaged errors, and `final_` ones, end it at once; others are collected
/// and the error is chosen from them when no planner gives a plan.
pub(crate) fn run(kind: Kind, planners: Vec<Planner<'_>>) -> Result<Planned, Error> {
    let mut problems = Vec::new();
    for planner in planners {
        match planner() {
            Ok(Some(planned)) => return Ok(planned),
            Ok(None) => {}
            Err(e) if matches!(e.kind, ErrorKind::Memory | ErrorKind::Damaged) || e.final_ => return Err(e),
            Err(e) => problems.push(e),
        }
    }
    Err(choose(kind, problems))
}

/// The error when every planner failed or none applied (imaging.py:788-812).
pub(crate) fn choose(kind: Kind, problems: Vec<Error>) -> Error {
    if problems.is_empty() {
        return nothing_applied(Some(kind));
    }
    // Phase 1: a problem left for a later reader is reported as such, before
    // either rule below (a 16-bit TIFF is "not yet", not "damaged").
    if let Some(e) = problems.iter().find(|p| p.needs_fallback) {
        return e.clone();
    }
    let first = |k: ErrorKind| problems.iter().find(|p| p.kind == k);
    // No libvips lines to put in front in Phase 1 (1.7 adds them here).
    let error = first(ErrorKind::TooBig)
        .or_else(|| first(ErrorKind::Unreadable))
        .or_else(|| {
            problems
                .iter()
                .find(|p| matches!(p.kind, ErrorKind::Value | ErrorKind::Damaged | ErrorKind::TooBig | ErrorKind::Unreadable))
        })
        .unwrap_or(&problems[0])
        .clone();
    if kind == Kind::Tiff && error.kind != ErrorKind::TooBig {
        // Every reader has turned down a file that starts like a TIFF.
        let note = problems
            .iter()
            .map(|p| p.to_string())
            .find(|t| !crate::text::py_strip(t).is_empty())
            .map(|t| messages::tiff_note(&t))
            .unwrap_or_default();
        return Error::damaged(messages::tiff_cant_open(&note));
    }
    error
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Fill;
    use std::cell::RefCell;

    struct Nothing;
    impl Fill for Nothing {
        fn fill(&self, _: &mut [u8], _: usize, _: u32, _: u32) -> Result<(), Error> {
            Ok(())
        }
    }

    fn planned(how: &str) -> Planned {
        let header = Header { how: how.into(), ..Header::new(Path::new("x.jpg"), Kind::Jpeg) };
        (header, Plan::Bands { fill: Box::new(Nothing), scratch: 0 })
    }

    /// Planners that give `answers` in turn, recording which ran.
    fn planners<'a>(ran: &'a RefCell<Vec<usize>>, answers: Vec<Result<Option<&'a str>, Error>>) -> Vec<Planner<'a>> {
        answers
            .into_iter()
            .enumerate()
            .map(|(i, a)| -> Planner<'a> {
                Box::new(move || {
                    ran.borrow_mut().push(i);
                    a.map(|o| o.map(planned))
                })
            })
            .collect()
    }

    fn err(kind: ErrorKind, text: &str) -> Error {
        Error::new(kind, text)
    }

    #[test]
    fn the_first_plan_wins() {
        let ran = RefCell::new(Vec::new());
        let p = planners(&ran, vec![Ok(None), Err(err(ErrorKind::Value, "v")), Ok(Some("third")), Ok(Some("fourth"))]);
        let (h, _) = run(Kind::Jpeg, p).ok().unwrap();
        assert_eq!(h.how, "third");
        assert_eq!(*ran.borrow(), vec![0, 1, 2]);
    }

    #[test]
    fn memory_damaged_and_final_stop_the_loop() {
        for stop in [err(ErrorKind::Memory, "m"), err(ErrorKind::Damaged, "d"), err(ErrorKind::Value, "f").final_()] {
            let ran = RefCell::new(Vec::new());
            let p = planners(&ran, vec![Err(err(ErrorKind::TooBig, "t")), Err(stop.clone()), Ok(Some("never"))]);
            let e = run(Kind::Jpeg, p).err().unwrap();
            assert_eq!((e.kind, e.reason.as_str()), (stop.kind, stop.reason.as_str()));
            assert_eq!(*ran.borrow(), vec![0, 1]);
        }
    }

    #[test]
    fn which_error_when_all_fail() {
        let pick = |problems: Vec<Error>| choose(Kind::Jpeg, problems);
        let (os, v, d, t, u) = (
            err(ErrorKind::Os, "os"),
            err(ErrorKind::Value, "value"),
            err(ErrorKind::Damaged, "damaged"),
            err(ErrorKind::TooBig, "too big"),
            Error::unreadable("unreadable", ["x: y"]),
        );
        let i = err(ErrorKind::Internal, "internal");
        assert_eq!(pick(vec![os.clone(), v.clone(), u.clone(), t.clone()]).reason, "too big");
        assert_eq!(pick(vec![os.clone(), v.clone(), u.clone()]).reason, "unreadable");
        assert_eq!(pick(vec![os.clone(), i.clone(), v.clone(), d.clone()]).reason, "value");
        assert_eq!(pick(vec![os.clone(), d.clone()]).reason, "damaged");
        assert_eq!(pick(vec![i.clone(), os.clone()]).reason, "internal");
        // Phase 1: needs_fallback first, whatever else there is.
        let later = err(ErrorKind::Os, "later").fallback();
        let e = pick(vec![t.clone(), later.clone(), u.clone()]);
        assert_eq!((e.reason.as_str(), e.needs_fallback), ("later", true));
        // Nothing applied, nothing failed.
        let e = pick(vec![]);
        assert_eq!(e.reason, messages::unreadable_kind(Some("JPEG")));
        assert!(e.needs_fallback);
    }

    #[test]
    fn tiff_rule() {
        let e = choose(Kind::Tiff, vec![err(ErrorKind::Internal, "  \n"), err(ErrorKind::Value, " first line\nsecond")]);
        assert_eq!(e.kind, ErrorKind::Damaged);
        assert_eq!(e.reason, messages::tiff_cant_open("first line"));
        assert!(e.reason.ends_with("\n(What the reader said: first line)"));
        let e = choose(Kind::Tiff, vec![err(ErrorKind::Value, "")]);
        assert_eq!(e.reason, messages::tiff_cant_open(""));
        assert!(!e.reason.contains("What the reader said"));
        let long = "x".repeat(200);
        assert_eq!(choose(Kind::Tiff, vec![err(ErrorKind::Value, &long)]).reason, messages::tiff_cant_open(&"x".repeat(160)));
        // TooBig is kept, and so is a problem left for later.
        assert_eq!(choose(Kind::Tiff, vec![err(ErrorKind::TooBig, "big")]).reason, "big");
        assert_eq!(choose(Kind::Tiff, vec![err(ErrorKind::Value, "16-bit").fallback()]).reason, "16-bit");
    }

    #[test]
    fn array_reader_kinds_run_no_planner() {
        let first = [
            Kind::Apng, Kind::JpegLs, Kind::JpegXl, Kind::Jpeg2k, Kind::JpegXr, Kind::Qoi, Kind::Dds, Kind::Exr,
            Kind::Rgbe, Kind::Psd, Kind::Raw, Kind::RawMaybe, Kind::Avif, Kind::Heif, Kind::Bmp, Kind::Pfm,
            Kind::Pam, Kind::Pnm, Kind::Ico, Kind::Cur, Kind::Pcx, Kind::Tga, Kind::Pillow,
        ];
        for k in first {
            assert!(array_first(k), "{k:?}");
            // The file does not exist: no planner reads it. The array readers
            // ported (`small::reads`) give the mapping's own error, final
            // (PHASE5_DESIGN 6.1 row 5, P5-6); the rest leave it for later.
            let e = plan(Path::new("no such file at all.xyz"), Some(k), Budget { ram: 1 << 30, workers: 2 }).err().unwrap();
            if k.dropped() {
                // PHASE5_DESIGN 4.10 (P5-8): said before any reader is tried
                let name = k.display_name().unwrap();
                if k == Kind::JpegXr {
                    // (Windows reads it: the words name the system that doesn't.)
                    assert!(e.reason.contains(messages::DROPPED_WORDS) && e.reason.contains("JPEG XR pictures on "), "{e:?}");
                } else {
                    assert_eq!(e.reason, messages::dropped_kind(name, name), "{k:?}");
                }
                assert!(!e.needs_fallback && e.final_, "{k:?}: {e:?}");
                continue;
            }
            if small::reads(k) || rare::reads(k) || k == Kind::Avif {
                assert!(!e.needs_fallback && e.final_, "{k:?}: {e:?}");
                assert_eq!(e.kind, ErrorKind::FileNotFound, "{k:?}");
                continue;
            }
            if k == Kind::Apng {
                // the PNG module's (P5-8)
                assert_eq!(e.kind, ErrorKind::FileNotFound, "{k:?}");
                continue;
            }
            assert!(e.needs_fallback, "{k:?}");
            assert_eq!(e.kind, ErrorKind::Unreadable);
            let want = if k == Kind::RawMaybe { messages::NOT_A_PICTURE.to_string() } else { messages::unreadable_kind(k.display_name()) };
            assert_eq!(e.reason, want, "{k:?}");
        }
        for k in [Kind::Png, Kind::Jpeg, Kind::Gif, Kind::Webp, Kind::Tiff, Kind::Fits, Kind::Svg] {
            assert!(!array_first(k), "{k:?}");
        }
        // Every kind this version drops is said so, whatever its place.
        for k in Kind::ALL.into_iter().filter(|k| k.dropped()) {
            let e = plan(Path::new("no such file at all.xyz"), Some(k), Budget { ram: 1 << 30, workers: 2 }).err().unwrap();
            assert!(e.reason.contains(messages::DROPPED_WORDS), "{k:?}: {e:?}");
            assert!(e.final_ && !e.needs_fallback, "{k:?}");
        }
    }
}
