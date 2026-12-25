//! What drawings cost on a null window (P6-F19), to be run by hand, each in a fresh
//! process: `DFV_DRAWING` is icon, chart, map or filters.

use super::*;

fn ms(t: Duration) -> f64 {
    t.as_secs_f64() * 1e3
}

/// Median, nine in ten, the most.
fn told(v: &mut [f64]) -> String {
    v.sort_by(f64::total_cmp);
    let at = |f: f64| v[((v.len() - 1) as f64 * f) as usize];
    format!("{:.2} ({:.2}, {:.2})", at(0.5), at(0.9), at(1.0))
}

fn drawing() -> (String, Vec<u8>) {
    let name = std::env::var("DFV_DRAWING").unwrap_or("chart".into());
    let data = match &name[..] {
        "icon" => drawings::icon(),
        "chart" => drawings::chart(),
        "map" => drawings::map(2.4),
        _ => drawings::filters(),
    };
    (name, data)
}

/// The view changed by `act`, till the window shows it (its own copying not counted).
fn step(v: &Viewer, act: impl FnOnce(&mut View, &Geom)) -> f64 {
    let win = v.win;
    let (own, t) = (win.seen(|s| s.showing), Instant::now());
    v.app(|a| a.change_view(act));
    win.update();
    ms(t.elapsed().saturating_sub(win.seen(|s| s.showing) - own))
}

/// Zoom and pan steps, 60 a second, with the drawing on the screen, or with a PNG of
/// its own size (`DFV_AS=png`), or of the size it is held at to be seen as large
/// (`DFV_AS=frame`); then how long the sharp part takes.
#[test]
#[ignore = "a measurement"]
fn step_times() {
    let (name, data) = drawing();
    let dir = folder("step-times", &[("1.svg", data)]);
    let (svg, png) = (dir.join("1.svg"), dir.join("1.png"));
    let kind = std::env::var("DFV_AS").unwrap_or("svg".into());
    let as_png = kind != "svg";
    let mut times = 1.0;
    {
        use dfv_engine::export::{formats, save, Request};
        let store = Arc::new(Store::open(&svg, PLENTY).unwrap());
        let mut req = Request::new(formats::save("png").unwrap());
        if kind == "frame" {
            let shown = Store::open_shown(&svg, PLENTY, How::default(), Arc::new(|| (2540.0, 1314.0))).unwrap();
            req.out_size = Some(shown.held_size());
            times = store.header().width as f64 / shown.held_size().0 as f64;
        }
        save(&store, &req, &png, &AtomicI32::new(0)).unwrap();
    }
    let v = Viewer::open(Some(if as_png { png } else { svg }), (2560, 1400));
    v.until_shown(if as_png { "1.png" } else { "1.svg" });
    v.win.seen(|s| s.blind = true);
    let rest = |since: Instant| v.win.run(Duration::from_millis(16).saturating_sub(since.elapsed()), || false);
    let (mut zooms, mut pans) = ([vec![], vec![]], vec![]);
    let middle = (1280.0, 650.0);
    for round in 0..2 {
        step(&v, |v, g| v.set_zoom([0.5, 1.2][round] * times, None, g));
        for k in 0..80 {
            let t = Instant::now();
            let way = if k / 10 % 2 == 0 { 120.0 } else { -120.0 };
            zooms[round].push(step(&v, |v, g| v.wheel(way, middle, g)));
            rest(t);
        }
        step(&v, |v, g| v.set_zoom([1.0, 8.0][round] * times, None, g));
        for k in 0..120 {
            let t = Instant::now();
            let way = (k as f64 / 9.0).cos();
            pans.push(step(&v, |v, g| v.pan_by(way * 40.0, way * 15.0, g)));
            rest(t);
        }
    }
    let [out, near] = &mut zooms;
    println!("STEP {name} {kind}: zoom {}; nearer {}; pan {}", told(out), told(near), told(&mut pans));
    if !as_png {
        let mut out = String::new();
        for zoom in [1.0, 2.0, 8.0, 40.0] {
            let (mut sharp, mut drawn) = (vec![], vec![]);
            for _ in 0..7 {
                step(&v, |v, g| *v = View::fitted(g));
                v.until("nothing drawn", |a| a.regions.asked().is_none());
                let t = Instant::now();
                step(&v, |v, g| v.set_zoom(zoom, None, g));
                v.until("the sharp part", |a| a.wants().is_none_or(|w| w.there));
                v.win.update();
                sharp.push(ms(t.elapsed()));
                drawn.push(v.app(|a| a.regions.have.as_ref().map_or(0.0, |h| h.ms)));
            }
            out += &format!("; {:.0} %: {}, drawing {}", zoom * 100.0, told(&mut sharp), told(&mut drawn));
        }
        println!("SHARP {name}{out}");
    }
    v.end(dir);
}

/// From nothing to a window (`DFV_SIZE`, 2560x1400) that shows the picture whole:
/// when it is opened, when it is loaded, and when it is seen.
#[test]
#[ignore = "a measurement"]
fn open_times() {
    let (name, data) = drawing();
    let dir = folder("open-times", &[("1.svg", data)]);
    let size = std::env::var("DFV_SIZE").ok().and_then(|v| v.split_once('x').map(|(w, h)| (w.parse().unwrap(), h.parse().unwrap())));
    let t = Instant::now();
    let v = Viewer::show(dir.join("1.svg"), size.unwrap_or((2560, 1400)), true, || ());
    let mut at = [None; 3];
    v.until("the picture", |a| {
        for (at, is) in at.iter_mut().zip([a.picture.is_some(), a.loaded.is_some(), a.complete]) {
            *at = at.or(is.then(|| ms(t.elapsed())));
        }
        at.iter().all(Option::is_some)
    });
    // (What the null window took to copy what it was given is the test's own.)
    let (own, paints) = v.win.seen(|s| (ms(s.showing), s.paints));
    at[2] = at[2].map(|at| at - own);
    println!("OPEN {name}: {:.2?} ({paints} paints)", at.map(Option::unwrap));
    v.end(dir);
}
