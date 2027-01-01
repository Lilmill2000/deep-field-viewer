//! The geometry of an export against the Python engine, to the last bit
//! (PHASE2_DESIGN §4.8, §8.4): is_level, box_extent, axis_crop_pixels,
//! _turn_area and its refusal, _turn_shrink, _turn_shrinks,
//! _turn_copy_bytes, and the dfv_core calls (sizes, flags, matrices) that
//! _native_resized and _native_turned make. Fixtures from
//! tests/fixtures/make_export.py.

mod common;

use std::fs;
use std::path::PathBuf;

use common::{Json, Parser};
use dfv_engine::export::geometry::{self, AffineCall, ResizeCall};

fn load(name: &str) -> Json {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures").join("export").join(name);
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(r"{} ({e}): run .venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make_export.py", path.display())
    });
    Parser::parse(&text)
}

fn list(j: &Json) -> &[Json] {
    match j {
        Json::List(v) => v,
        other => panic!("not a list: {other:?}"),
    }
}

fn boolean(j: &Json) -> bool {
    match j {
        Json::Bool(b) => *b,
        other => panic!("not a bool: {other:?}"),
    }
}

fn num(j: &Json) -> f64 {
    j.num().unwrap_or_else(|| panic!("not a number: {j:?}"))
}

fn nums(j: &Json) -> Vec<f64> {
    list(j).iter().map(num).collect()
}

/// Whether sine and cosine are those Python's were on Windows, to the last bit. (The
/// C runtime of Windows on Arm has its own, whose last bit nobody has promised.)
fn exact() -> bool {
    cfg!(all(windows, target_arch = "x86_64")) && !common::translated()
}

/// Exact equality, bit for bit (0.0 and -0.0 apart too). Elsewhere than on
/// Windows the system's own sine and cosine may differ in the last bit.
fn same(got: &[f64], want: &[f64], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}");
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        let near = !exact() && (g - w).abs() <= 1e-12 * (1.0 + w.abs());
        assert!(near || g.to_bits() == w.to_bits(), "{what}[{i}]: {g:?} / {w:?} (all: {got:?} / {want:?})");
    }
}

fn check_resize(got: &ResizeCall, want: &Json, src: (u32, u32), what: &str) {
    assert_eq!(want.at("op").str(), Some("resize"), "{what}");
    assert_eq!([got.region[2] as f64, got.region[3] as f64].as_slice(), nums(want.at("src")).as_slice(), "{what} source size");
    assert!(got.region[0] + got.region[2] <= src.0 && got.region[1] + got.region[3] <= src.1, "{what}");
    assert_eq!((got.w as f64, got.h as f64), (num(want.at("w")), num(want.at("h"))), "{what}");
    assert_eq!(got.linear, boolean(want.at("linear")), "{what}");
    match (&got.crop, want.at("box")) {
        (None, Json::Null) => {}
        (Some(b), w) => same(b, &nums(w), &format!("{what} box")),
        (None, w) => panic!("{what}: no box, Python's {w:?}"),
    }
}

fn check_affine(got: &AffineCall, want: &Json, what: &str) {
    assert_eq!(want.at("op").str(), Some("affine"), "{what}");
    assert_eq!([got.src.0 as f64, got.src.1 as f64].as_slice(), nums(want.at("src")).as_slice(), "{what} source size");
    assert_eq!((got.w as f64, got.h as f64), (num(want.at("w")), num(want.at("h"))), "{what}");
    assert!(!boolean(want.at("black_outside")), "{what}");
    same(&got.matrix, &nums(want.at("matrix")), &format!("{what} matrix"));
}

#[test]
fn geometry_like_python() {
    let j = load("geometry.json");
    let cases = list(&j);
    let (mut turned, mut refused, mut shrunk, mut edge) = (0, 0, 0, 0);
    for (n, e) in cases.iter().enumerate() {
        let sw = num(e.at("sw")) as u32;
        let sh = num(e.at("sh")) as u32;
        let b: [f64; 4] = nums(e.at("box")).try_into().unwrap();
        let angle = num(e.at("angle"));
        let out_w = num(e.at("out_w")) as u32;
        let out_h = num(e.at("out_h")) as u32;
        let linear = boolean(e.at("linear"));
        let what = format!("case {n}: {sw}x{sh} box {b:?} angle {angle:?} out {out_w}x{out_h}");

        assert_eq!(geometry::is_level(angle), boolean(e.at("level")), "{what}");
        let (ex, ey) = geometry::box_extent(b[2], b[3], angle);
        same(&[ex, ey], &nums(e.at("extent")), &format!("{what} box_extent"));
        let (x, y, w, h) = geometry::axis_crop_pixels(b, sw, sh);
        same(&[x as f64, y as f64, w as f64, h as f64], &nums(e.at("axis_crop")), &format!("{what} axis_crop_pixels"));
        assert_eq!(geometry::turn_shrinks(b[2], out_w), boolean(e.at("shrinks")), "{what}");

        let scale = out_w as f64 / b[2];
        match geometry::turn_area(sw, sh, b, angle, scale) {
            Ok((x0, y0, x1, y1)) => {
                assert!(e.at("turn_area_error").is_null(), "{what}");
                let (got, want) = ([x0 as f64, y0 as f64, x1 as f64, y1 as f64], nums(e.at("turn_area")));
                // (At 45 degrees an edge of the area can fall on a whole pixel:
                // that last bit then reads one row or column more or less of
                // the margin, and everything after it counts from there.)
                if !exact() && got != want[..] && got.iter().zip(&want).all(|(g, w)| (g - w).abs() <= 1.0) {
                    edge += 1;
                    continue;
                }
                same(&got, &want, &format!("{what} turn_area"));
            }
            Err(err) => {
                assert_eq!(Some(err.reason.as_str()), e.at("turn_area_error").str(), "{what}");
                refused += 1;
            }
        }
        match geometry::turn_shrink(sw, sh, b, angle, scale) {
            Ok(t) => {
                let got = [
                    t.x0 as f64, t.y0 as f64, t.x1 as f64, t.y1 as f64, t.bx, t.by, t.bw, t.bh, t.mw as f64, t.mh as f64,
                ];
                same(&got, &nums(e.at("turn_shrink")), &format!("{what} turn_shrink"));
            }
            Err(err) => assert_eq!(Some(err.reason.as_str()), e.at("turn_shrink_error").str(), "{what}"),
        }
        match geometry::turn_copy_bytes(sw, sh, b, angle, out_w) {
            Ok(bytes) => assert_eq!(Some(bytes as f64), e.at("copy_bytes").num(), "{what} turn_copy_bytes"),
            Err(err) => assert_eq!(Some(err.reason.as_str()), e.at("copy_bytes_error").str(), "{what}"),
        }

        // _native_turned
        let calls = list(e.at("turned"));
        match geometry::turned_plan(sw, sh, b, angle, out_w, out_h, linear) {
            Ok(plan) => {
                assert!(e.at("turned_error").is_null(), "{what}");
                let mut at = 0;
                if let Some(r) = &plan.resize {
                    check_resize(r, &calls[0], (sw, sh), &format!("{what} turned resize"));
                    at = 1;
                    shrunk += 1;
                }
                assert_eq!(calls.len(), at + 1, "{what}: {calls:?}");
                check_affine(&plan.affine, &calls[at], &format!("{what} turned affine"));
                turned += 1;
            }
            Err(err) => {
                assert_eq!(Some(err.reason.as_str()), e.at("turned_error").str(), "{what}");
                assert!(calls.is_empty(), "{what}");
            }
        }

        // _native_resized of the level crop
        let calls = list(e.at("resized"));
        let plan = geometry::resized_plan(w, h, out_w, out_h, linear);
        let mut at = 0;
        if let Some(r) = &plan.resize {
            check_resize(r, &calls[0], (w, h), &format!("{what} resized resize"));
            assert_eq!(r.region, [0, 0, w, h], "{what}");
            at = 1;
        }
        match &plan.affine {
            Some(a) => {
                check_affine(a, &calls[at], &format!("{what} resized affine"));
                at += 1;
            }
            None => {}
        }
        assert_eq!(calls.len(), at, "{what}: {calls:?}");
    }
    println!("geometry: {} cases, {edge} a pixel off; {turned} turned ({shrunk} shrunk first), {refused} refused", cases.len());
    assert!(edge * 50 < cases.len(), "{edge} of {}", cases.len());
    assert!(cases.len() > 600 && turned > 400 && shrunk > 100 && refused > 10);
}
