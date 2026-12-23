//! What the panel knows, without a control or a window: sizes, resolution,
//! print shapes, the read-outs, the names offered (deep_field_viewer.py
//! 1466-1797 and 2289-2571). The tests put it through `tables/panel.txt`, what
//! 1.1.0's own panel said after each of some thousand changes.
//!
//! Beyond Python (2026-12-21): "inf" and "1e999" are no sizes and no PPI.
//! 1.1.0 stopped with an error inside. An output of 4,294,967,295 pixels a
//! side or more is refused here, for the engine's sizes end there. 1.1.0 offered
//! it a name.

use std::path::Path;

use dfv_engine::error::{plain_words, Doing};
use dfv_engine::export::extra;
use dfv_engine::export::formats::{self, SaveFormat};
use dfv_engine::export::geometry::is_level;
use dfv_engine::meta::KEEP_LOCATION;
use dfv_engine::text::{py_float, py_strip, round_half_even};

use super::cropbox::{output_size, whole, CropBox};
use super::words;
use crate::cmd_info::py_g;
use crate::viewer::ui::style::Role;

/// Labs trim the edges: nothing that matters in the outer quarter of an inch.
const TRIMMED: f64 = 0.25;
/// Print labs warn below this many pixels per inch.
const PPI_LEAST: f64 = 120.0;
/// The least that is usually recommended.
const PPI_USUAL: f64 = 180.0;
/// What a picture for a screen says its resolution is. Screens ignore it.
const SCREEN_PPI: f64 = 96.0;

/// The three ways to say how big the output is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// "Resolution": pixels.
    #[default]
    Screen,
    /// Inches and pixels per inch.
    Print,
    /// "Freeform": any shape, at a scale.
    Free,
}

/// The panel's settings, as its controls show them. What is typed is kept as it
/// was typed, readable or not.
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub mode: Mode,
    /// A print's width and height in inches.
    pub print: [String; 2],
    /// Which of `words::SIZES` is picked; None: "Custom".
    pub size: Option<usize>,
    /// Pixels per inch, or `words::NATIVE`: the crop's own pixels.
    pub ppi: String,
    /// The width and height in pixels.
    pub screen: [String; 2],
    /// Which of `words::SCREENS` is picked; None: "Custom".
    pub known_screen: Option<usize>,
    /// Percent.
    pub scale: f64,
    /// Off: the whole picture is exported as it is.
    pub cropping: bool,
    pub format: &'static SaveFormat,
    /// The format picked last in "Save as".
    pub save_as: &'static SaveFormat,
    /// Each format's own quality and lossless tick, once they were changed.
    kept: Vec<(&'static str, u8, bool)>,
    pub srgb: bool,
    pub linear: bool,
    pub thirds: bool,
    pub safe: bool,
    /// Leave out of the file where the picture was taken, and with `no_details`
    /// everything else that is told beside it (6.4).
    pub no_location: bool,
    pub no_details: bool,
}

impl Default for Model {
    fn default() -> Model {
        let pair = |w: &str, h: &str| [w.to_string(), h.to_string()];
        Model {
            mode: Mode::Screen,
            print: pair("36", "24"),
            size: words::SIZES.iter().position(|s| *s == "24 x 36"),
            ppi: "300".into(),
            screen: pair("1920", "1080"),
            known_screen: Some(0),
            scale: 100.0,
            cropping: false,
            format: &formats::SAVE[0],
            save_as: &formats::SAVE[1],
            kept: Vec::new(),
            srgb: false,
            linear: false,
            thirds: false,
            safe: false,
            no_location: !KEEP_LOCATION,
            no_details: false,
        }
    }
}

/// What an export now would make.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Output {
    pub width: u32,
    pub height: u32,
    /// None: the picture's own.
    pub ppi: Option<f64>,
}

/// The lines under the sizes. (`size` can be two.)
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReadOut {
    pub crop: String,
    pub size: String,
    pub note: String,
    /// The note's.
    pub colour: Role,
}

/// The formats offered, in their order: all that the engine writes now.
pub fn offered() -> Vec<&'static SaveFormat> {
    extra::TABLE.iter().filter(|row| extra::ready(row.key)).filter_map(|row| formats::save(row.key)).collect()
}

/// Two numbers over zero, or None.
fn sizes(typed: &[String; 2]) -> Option<(f64, f64)> {
    let size = |s: &String| py_float(s).filter(|x| *x > 0.0 && x.is_finite());
    Some((size(&typed[0])?, size(&typed[1])?))
}

/// The two halves of "8 x 10".
fn halves(label: &str) -> [String; 2] {
    let (a, b) = label.split_once(" x ").unwrap_or((label, label));
    [a.into(), b.into()]
}

/// What the controls do. After each of them the box takes the shape there is
/// then: `crop.set_aspect(model.aspect())`.
impl Model {
    /// A print size is picked. It lies as the one before did.
    pub fn pick_size(&mut self, size: Option<usize>) {
        self.size = size;
        let Some(label) = size.and_then(|i| words::SIZES.get(i)) else { return };
        let (w, h) = self.print_size();
        self.print = halves(label);
        if w >= h {
            self.print.reverse();
        }
    }

    /// `print` was typed in.
    pub fn size_typed(&mut self) {
        let (w, h) = self.print_size();
        let label = format!("{} x {}", py_g(w.min(h)), py_g(w.max(h)));
        self.size = words::SIZES.iter().position(|s| *s == label);
    }

    pub fn pick_screen(&mut self, screen: Option<usize>) {
        self.known_screen = screen;
        if let Some((label, _)) = screen.and_then(|i| words::SCREENS.get(i)) {
            self.screen = halves(label);
        }
    }

    /// `screen` was typed in.
    pub fn screen_typed(&mut self) {
        let (w, h) = self.screen_size();
        let label = format!("{w} x {h}");
        self.known_screen = words::SCREENS.iter().position(|s| s.0 == label);
    }

    /// "Swap W/H", of the print or the screen, whichever is shown.
    pub fn swap(&mut self) {
        if self.mode == Mode::Print {
            self.print.reverse();
        } else {
            self.screen.reverse();
            self.screen_typed();
        }
    }

    /// The box a picture of this size starts with; None: no crop. A print turns
    /// to lie as the picture does, a screen keeps its shape.
    pub fn new_box(&mut self, (width, height): (u32, u32)) -> Option<CropBox> {
        if !self.cropping {
            return None;
        }
        let (w, h) = self.print_size();
        if self.mode == Mode::Print && (width >= height) != (w >= h) {
            self.print = [py_g(h), py_g(w)];
        }
        Some(CropBox::new(width, height, self.aspect()))
    }

    /// A format's quality and lossless tick, as they were left.
    pub fn quality(&self, format: &SaveFormat) -> (u8, bool) {
        let kept = self.kept.iter().find(|k| k.0 == format.key);
        let first = if format.quality == 0 { 90 } else { format.quality };
        kept.map_or((first, false), |k| (k.1, k.2 && format.lossless))
    }

    pub fn keep_quality(&mut self, format: &SaveFormat, quality: u8, lossless: bool) {
        self.kept.retain(|k| k.0 != format.key);
        self.kept.push((format.key, quality.clamp(1, 100), lossless));
    }
}

/// `[export]` in window.ini, under 1.1.0's own names; it had no "remove_...".
impl Model {
    pub fn settings(&self) -> Vec<(String, String)> {
        let mut all = vec![
            ("format".to_string(), self.format.key.to_string()),
            ("save_as_format".to_string(), self.save_as.key.to_string()),
        ];
        for (key, quality, lossless) in &self.kept {
            all.push((format!("quality/{key}"), quality.to_string()));
            all.push((format!("lossless/{key}"), lossless.to_string()));
        }
        all.push(("remove_location".into(), self.no_location.to_string()));
        all.push(("remove_details".into(), self.no_details.to_string()));
        all
    }

    /// One line of it, read. What makes no sense (any more) is left out.
    pub fn restore(&mut self, name: &str, value: &str) {
        match name {
            "remove_location" => return self.no_location = value.parse().unwrap_or(self.no_location),
            "remove_details" => return self.no_details = value.parse().unwrap_or(self.no_details),
            _ => {}
        }
        let (what, key) = name.split_once('/').unwrap_or((name, value));
        let Some(format) = offered().into_iter().find(|f| f.key == key) else { return };
        let (quality, lossless) = self.quality(format);
        match what {
            "format" => self.format = format,
            "save_as_format" => self.save_as = format,
            "quality" => self.keep_quality(format, value.parse().unwrap_or(quality), lossless),
            "lossless" => self.keep_quality(format, quality, value == "true"),
            _ => {}
        }
    }
}

/// What the settings come to.
impl Model {
    /// Inches; 36 x 24 while the fields can't be read.
    fn print_size(&self) -> (f64, f64) {
        sizes(&self.print).unwrap_or((36.0, 24.0))
    }

    /// Pixels; 1920 x 1080 while the fields can't be read.
    fn screen_size(&self) -> (u32, u32) {
        sizes(&self.screen).map(|(w, h)| (w as u32, h as u32)).filter(|s| s.0 > 0 && s.1 > 0).unwrap_or((1920, 1080))
    }

    /// Width over height, for the box to keep; None: any.
    pub fn aspect(&self) -> Option<f64> {
        let (w, h) = match self.mode {
            Mode::Free => return None,
            Mode::Print => self.print_size(),
            Mode::Screen => {
                let (w, h) = self.screen_size();
                (w as f64, h as f64)
            }
        };
        Some(w / h)
    }

    /// The trim line's place, as shares of the box's width and height (of a tiny
    /// print below 0: there is none); None: not wanted.
    pub fn trim_line(&self) -> Option<(f64, f64)> {
        let (w, h) = self.print_size();
        (self.safe && self.mode == Mode::Print).then_some((1.0 - 2.0 * TRIMMED / w, 1.0 - 2.0 * TRIMMED / h))
    }

    /// The output for this box, or the words that say why there is none.
    pub fn output(&self, crop: &CropBox) -> Result<Output, String> {
        let (w, h) = crop.dims();
        let ((width, height), ppi) = match self.mode {
            Mode::Screen => (self.screen_size(), Some(SCREEN_PPI)),
            Mode::Free => {
                let scale = self.scale / 100.0;
                ((whole(w * scale), whole(h * scale)), None)
            }
            Mode::Print => {
                let typed = py_strip(&self.ppi);
                let ppi = if typed.to_lowercase().starts_with("native") {
                    None
                } else {
                    Some(py_float(typed).filter(|p| *p > 0.0 && p.is_finite()).ok_or(words::ENTER_PPI)?)
                };
                let print = self.print_size();
                let size = output_size((w, h), print, ppi);
                (size, Some(size.0 as f64 / print.0))
            }
        };
        // (`whole` ends there: the real size is this or more.)
        if width.max(height) == u32::MAX {
            return Err(words::TOO_BIG.into());
        }
        Ok(Output { width, height, ppi })
    }

    /// What Export and Preview make now, or what they say instead. `crop`: None
    /// when the whole picture is exported. `picture`: its size.
    pub fn export(&self, crop: Option<&CropBox>, picture: (u32, u32)) -> Result<Output, String> {
        let out = match crop {
            Some(crop) => self.output(crop)?,
            None if self.cropping => return Err(words::NO_BOX.into()),
            None => Output { width: picture.0, height: picture.1, ppi: None },
        };
        let (_, lossless) = self.quality(self.format);
        formats::check_size(self.format, out.width.into(), out.height.into(), Some(lossless))
            .map_err(|e| plain_words(&e, Doing::Save))?;
        Ok(out)
    }

    /// Whether the export is smaller than the box: linear light does nothing otherwise.
    pub fn shrinks(&self, crop: Option<&CropBox>) -> bool {
        crop.is_some_and(|crop| {
            let (w, h) = crop.dims();
            self.output(crop).is_ok_and(|o| (o.width as f64) < w * 0.999 || (o.height as f64) < h * 0.999)
        })
    }

    /// `crop`: None when the whole picture is exported. `picture`: its size.
    pub fn read_out(&self, crop: Option<&CropBox>, picture: (u32, u32)) -> ReadOut {
        let Some(crop) = crop else {
            if self.cropping {
                return ReadOut::default();
            }
            let size = words::whole_picture(picture);
            return ReadOut { crop: String::new(), size, note: words::EVERY_PIXEL.into(), colour: Role::Good };
        };
        let (w, h) = crop.dims();
        let level = is_level(crop.angle);
        let print = self.mode == Mode::Print;
        // The picture's own pixels for each inch of the print.
        let native = w / self.print_size().0;
        let detail = words::detail(native);
        let crop_line = words::source(w, h, (!level).then_some(crop.angle));
        let out = match self.output(crop) {
            Ok(out) => out,
            Err(why) => return ReadOut { crop: crop_line, size: detail, note: why, colour: Role::Bad },
        };
        let line = words::output(out.width, out.height);
        let size = if print { format!("{detail}\n{line}") } else { line };
        let width = out.width as f64;
        let ppi = out.ppi.unwrap_or_default();
        let (note, colour) = if let Some(limit) = words::too_big(self.format, out.width, out.height, print) {
            (limit, Role::Bad)
        } else if width == round_half_even(w) && out.height as f64 == round_half_even(h) {
            (if level { words::EVERY_SOURCE_PIXEL } else { words::SAME_COUNT }.into(), Role::Good)
        } else if print && ppi > native * 1.001 {
            (words::upsampling(ppi / native, native), Role::Warn)
        } else if print && ppi < PPI_LEAST {
            (words::labs_warn(PPI_LEAST), Role::Bad)
        } else if print && ppi < PPI_USUAL {
            (words::below_usual(PPI_USUAL), Role::Warn)
        } else if print {
            (words::shrunk(ppi / native), Role::Good)
        } else if width > w * 1.001 {
            (words::blown_up(width / w, self.mode == Mode::Free), Role::Warn)
        } else {
            (words::scaled_down(w / width), Role::Good)
        };
        ReadOut { crop: crop_line, size, note, colour }
    }

    /// The name offered for what `export` said, without folder and extension.
    /// `picture`: its file.
    pub fn name(&self, picture: &Path, crop: Option<&CropBox>, out: &Output) -> String {
        let stem = picture.file_stem().unwrap_or_default().to_string_lossy();
        let Some(crop) = crop else {
            let ext = picture.extension().unwrap_or_default().to_string_lossy().to_lowercase();
            let same_kind = self.format.ext.strip_prefix('.') == Some(&ext);
            return format!("{stem}{}", if same_kind { "_export" } else { "" });
        };
        let size = match self.mode {
            Mode::Screen => format!("{}x{}", out.width, out.height),
            Mode::Free => format!("crop_{}x{}", out.width, out.height),
            Mode::Print => {
                let (w, h) = self.print_size();
                format!("{}x{}in_{:.0}ppi", py_g(w), py_g(h), out.ppi.unwrap_or_default())
            }
        };
        let turned = if is_level(crop.angle) { String::new() } else { format!("_rot{}", words::angle(crop.angle)) };
        format!("{stem}_{size}{turned}")
    }
}

#[cfg(test)]
mod tests {
    use super::super::cropbox::Grip;
    use super::*;

    /// Every line of the table (its columns are explained in `tables/make.py`).
    #[test]
    fn the_panel_says_what_python_says() {
        let mut m = Model::default();
        let mut crop: Option<CropBox> = None;
        let (mut file, mut picture) = ("", (0, 0));
        let mut want = vec![String::new(); 6];
        let (mut new, mut modes) = (0, [0; 3]);
        for (n, line) in include_str!("tables/panel.txt").lines().enumerate() {
            let (done, texts) = line.split_once('\t').unwrap();
            let before = want.clone();
            for (old, text) in want.iter_mut().zip(texts.split('\t')).filter(|(_, text)| *text != "~") {
                *old = text.replace("\\n", "\n");
            }
            let (what, how) = done.split_once(' ').unwrap_or((done, ""));
            let word: Vec<&str> = how.splitn(4, ' ').collect();
            let number = |i: usize| word[i].parse::<f64>().unwrap();
            let typed = || how.split_once('|').map(|(a, b)| [a.to_string(), b.to_string()]).unwrap();
            let mut shape = false;
            match what {
                "open" => {
                    picture = (number(0) as u32, number(1) as u32);
                    file = how.splitn(3, ' ').nth(2).unwrap();
                    crop = m.new_box(picture);
                }
                "crop" if m.cropping != (how == "1") => {
                    m.cropping = !m.cropping;
                    crop = m.new_box(picture);
                }
                "crop" => {}
                "mode" => {
                    m.mode = [("screen", Mode::Screen), ("print", Mode::Print), ("free", Mode::Free)]
                        .into_iter()
                        .find(|(name, _)| *name == how)
                        .unwrap()
                        .1;
                    shape = true;
                }
                "pick_size" => {
                    m.pick_size(words::SIZES.iter().position(|s| *s == how));
                    shape = how != words::CUSTOM;
                }
                "pick_screen" => {
                    m.pick_screen(words::SCREENS.iter().position(|s| words::screen(*s) == how));
                    shape = how != words::CUSTOM;
                }
                "print" => {
                    m.print = typed();
                    m.size_typed();
                    shape = true;
                }
                "screen" => {
                    m.screen = typed();
                    m.screen_typed();
                    shape = true;
                }
                "swap" => {
                    m.swap();
                    shape = true;
                }
                "ppi" => m.ppi = how.into(),
                "scale" => m.scale = number(0),
                "format" => m.format = formats::save(how).unwrap(),
                "quality" => m.keep_quality(m.format, number(0) as u8, word[1] == "1"),
                "safe" => m.safe = how == "1",
                "turn" => crop.as_mut().unwrap().set_angle(number(0), None),
                "largest" => crop.as_mut().unwrap().largest(),
                "centre" => crop.as_mut().unwrap().centre(),
                "drag" => {
                    let b = crop.as_mut().unwrap();
                    let (grip, to): (Grip, _) = ((number(0), number(1)), word[2..].join(" "));
                    let (x, y) = to.split_once(' ').map(|(x, y)| (x.parse().unwrap(), y.parse().unwrap())).unwrap();
                    let drag = if b.free { CropBox::drag_free } else { CropBox::drag_corner };
                    drag(b, b.point((-grip.0, -grip.1)), grip, x, y);
                }
                "put" => {
                    let b = crop.as_mut().unwrap();
                    (b.cx, b.cy, b.w, b.h, b.angle) = (b.sw / 2.0, b.sh / 2.0, number(0), number(1), number(2));
                }
                _ => panic!("line {}: {done}", n + 1),
            }
            if let Some(b) = crop.as_mut() {
                if shape {
                    b.set_aspect(m.aspect());
                }
                let there: Vec<f64> = want[1].split(' ').map(|v| v.parse().unwrap()).collect();
                let here = [b.cx, b.cy, b.w, b.h, b.angle];
                // (`cropbox.rs` has the closer test. This much a drag may differ on another system.)
                assert!(here.iter().zip(&there).all(|(a, b)| (a - b).abs() < 1e-6), "line {}: {done}: {b:?}, {there:?}", n + 1);
                // The texts are made from the very numbers Python had.
                (b.cx, b.cy, b.w, b.h, b.angle) = (there[0], there[1], there[2], there[3], there[4]);
                if b.free {
                    b.aspect = b.w / b.h;
                }
            } else {
                assert_eq!(want[1], "", "line {}: {done}", n + 1);
            }

            let crop = crop.as_ref();
            let (quality, lossless) = m.quality(m.format);
            let picked = |i: Option<usize>, labels: Vec<String>| i.map_or(words::CUSTOM.into(), |i| labels[i].clone());
            let linear = if want[0].contains("|?|") { "?" } else { ["0", "1"][m.shrinks(crop) as usize] };
            let fields = [
                m.print.join("|"),
                picked(m.size, words::SIZES.map(String::from).to_vec()),
                m.screen.join("|"),
                picked(m.known_screen, words::SCREENS.map(words::screen).to_vec()),
                linear.into(),
                quality.to_string(),
                (lossless as u8).to_string(),
                m.trim_line().map_or(String::new(), |(w, h)| format!("{w:.6} {h:.6}")),
            ];
            let said = m.read_out(crop, picture);
            let colour = match said.colour {
                Role::Good => "good",
                Role::Warn => "warn",
                Role::Bad => "bad",
                other => panic!("line {}: {other:?}", n + 1),
            };
            let ended = match m.export(crop, picture) {
                Ok(out) => format!("name:{}", m.name(Path::new(file), crop, &out)),
                Err(why) => why,
            };
            let got = [fields.join("|"), want[1].clone(), said.crop, said.size, format!("{colour} {}", said.note), ended];
            assert_eq!(got.as_slice(), want, "line {}: {done}", n + 1);
            new += (want != before) as u32;
            modes[m.mode as usize] += (want != before && crop.is_some()) as u32;
        }
        println!("{new} cases that differ from the one before, {modes:?} with a box in each mode");
        assert!(new >= 2000 && modes.iter().all(|&n| n >= 400));
    }

    fn with(change: impl Fn(&mut Model)) -> Model {
        let mut m = Model { cropping: true, ..Model::default() };
        change(&mut m);
        m
    }

    #[test]
    fn a_turned_crop_has_its_angle_in_the_name() {
        let mut m = with(|m| m.mode = Mode::Print);
        let mut crop = m.new_box((6000, 4000)).unwrap();
        let name = |m: &Model, crop: &CropBox| m.name(Path::new("in/M31.tif"), Some(crop), &m.output(crop).unwrap());
        assert_eq!(name(&m, &crop), "M31_36x24in_300ppi");
        for (angle, end) in [(3.4, "_rot3.4"), (-12.504, "_rot-12.5"), (190.0, "_rot-170"), (0.001, "_rot0"), (1e-7, "")] {
            crop.set_angle(angle, None);
            assert_eq!(name(&m, &crop), format!("M31_36x24in_300ppi{end}"));
        }
        crop.set_angle(45.0, None);
        m.mode = Mode::Screen;
        assert_eq!(name(&m, &crop), "M31_1920x1080_rot45");
    }

    #[test]
    fn a_size_that_is_no_number_or_endless_is_not_used() {
        let picture = (6000, 4000);
        for bad in ["inf", "1e999", "nan", "0", "-1", "", "8,5"] {
            let mut m = with(|m| m.mode = Mode::Print);
            m.print[0] = bad.into();
            m.size_typed();
            assert_eq!((m.aspect(), m.size), (Some(1.5), Some(7)), "{bad}");
            m.ppi = bad.into();
            let crop = m.new_box(picture).unwrap();
            assert_eq!(m.output(&crop), Err(words::ENTER_PPI.into()), "{bad}");
            assert!(!m.shrinks(Some(&crop)));
            m.mode = Mode::Screen;
            m.screen[1] = bad.into();
            m.screen_typed();
            assert_eq!((m.aspect(), m.known_screen), (Some(1920.0 / 1080.0), Some(0)), "{bad}");
        }
    }

    /// Readable, and beyond any picture: refused, not made smaller without a word.
    #[test]
    fn a_size_beyond_the_engines_is_refused() {
        let picture = (6000, 4000);
        let ends = |m: &Model| {
            let crop = CropBox::new(picture.0, picture.1, m.aspect());
            (m.read_out(Some(&crop), picture).note, m.export(Some(&crop), picture))
        };
        let refused = || (words::TOO_BIG.to_string(), Err(words::TOO_BIG.to_string()));
        // (TIFF has no limit of its own in the table.)
        let tiff = |m: &mut Model| m.format = formats::save("tiff").unwrap();
        for (w, h, ppi) in [("1e300", "1e-300", "1e300"), ("9999995", "2.5", "600"), ("2.5", "9999995", "600")] {
            let m = with(|m| {
                tiff(m);
                (m.mode, m.print, m.ppi) = (Mode::Print, [w.into(), h.into()], ppi.into());
            });
            assert_eq!(ends(&m), refused(), "{w} x {h}");
        }
        for (w, held) in [("4294967294", true), ("4294967295", false), ("5000000000", false)] {
            let m = with(|m| {
                tiff(m);
                m.screen = [w.into(), "1".into()];
            });
            let (note, out) = ends(&m);
            if held {
                assert_eq!(out, Ok(Output { width: 4_294_967_294, height: 1, ppi: Some(SCREEN_PPI) }));
            } else {
                assert_eq!((note, out), refused(), "{w}");
            }
        }
    }

    #[test]
    fn only_what_the_engine_writes_is_offered() {
        let keys: Vec<&str> = offered().iter().map(|f| f.key).collect();
        assert!(["jpeg", "png", "tiff"].iter().all(|k| keys.contains(k)), "{keys:?}");
        assert!(keys.iter().all(|k| extra::ready(k)));
        assert_eq!(keys.len(), extra::TABLE.iter().filter(|r| extra::ready(r.key)).count());
        assert_eq!((Model::default().format.key, Model::default().save_as.key), ("jpeg", "png"));
    }

    #[test]
    fn the_settings_come_back() {
        let mut m = Model { format: formats::save("tiff").unwrap(), ..Model::default() };
        let jpeg = formats::save("jpeg").unwrap();
        m.keep_quality(jpeg, 80, false);
        m.keep_quality(jpeg, 71, false);
        let kept = m.settings();
        let mut back = Model::default();
        for (name, value) in &kept {
            back.restore(name, value);
        }
        assert_eq!((back.quality(jpeg), back.settings()), ((71, false), kept));
        // The tick too, whichever format has one.
        for (tick, lossless) in [("true", true), ("false", false)] {
            back.restore("lossless/jpeg", tick);
            assert_eq!(back.settings()[3], ("lossless/jpeg".to_string(), tick.to_string()));
            for format in offered() {
                let mut left = Model::default();
                left.keep_quality(format, 71, lossless);
                let mut back = Model::default();
                left.settings().iter().for_each(|(name, value)| back.restore(name, value));
                assert_eq!((back.quality(format), &back), ((71, lossless && format.lossless), &left), "{}", format.key);
            }
        }
        // Damaged, or from a version that writes more: nothing changes.
        let before = back.clone();
        for (name, value) in
            [("format", "docx"), ("format", ""), ("quality/jpeg", "x"), ("quality/docx", "5"), ("quality", "5"), ("", "")]
        {
            back.restore(name, value);
        }
        assert_eq!(back, before);
        // The lossless tick is the format's own, and only where there is one.
        m.keep_quality(jpeg, 71, true);
        assert_eq!(m.quality(jpeg), (71, false));
        assert_eq!(m.quality(formats::save("webp").unwrap()), (90, false));
    }

    #[test]
    fn a_format_that_cannot_hold_the_picture_is_refused() {
        let mut m = Model { format: formats::save("webp").unwrap(), ..Model::default() };
        let picture = (14_000, 12_000);
        let why = m.export(None, picture).unwrap_err();
        assert!(why.starts_with("Lossy WebP can't hold more than 150 million pixels (this is 14,000 x 12,000"), "{why}");
        m.keep_quality(m.format, 90, true);
        assert_eq!(m.export(None, picture), Ok(Output { width: 14_000, height: 12_000, ppi: None }));
    }

    #[test]
    fn without_a_box_there_is_nothing_to_crop() {
        let m = with(|_| ());
        assert_eq!(m.read_out(None, (9, 9)), ReadOut::default());
        assert_eq!(m.export(None, (9, 9)), Err(words::NO_BOX.into()));
    }
}
