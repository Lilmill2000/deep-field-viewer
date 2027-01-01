//! One line of words: which font each letter comes from, which way it runs and
//! where its glyphs stand. In a run of one font HarfBuzz's rules say that, as
//! in GTK and Qt (harfrust is HarfBuzz in Rust; swash has rules of its own, but
//! they draw Hindi and Bengali names with other letters and panic over some).

use std::collections::HashMap;
use std::ops::Range;
use std::panic::{catch_unwind, AssertUnwindSafe};

use harfrust::{Buffer, BufferFlags, Direction, ShapeOptions, ShapePlan, ShaperFont};
use swash::text::cluster::{CharCluster, Parser, Token};
use swash::text::{BidiClass, BracketType, Category, Codepoint, Script};

use super::find::{Face, Found};
use super::letters;

/// Not a font of `Found::slots`: the letters built in, and the box for a
/// letter that no font has.
pub const BUILT_IN: u16 = u16::MAX - 1;
pub const BOX: u16 = u16::MAX;

/// How wide the box is, in ems.
pub const BOX_STEP: f32 = 0.65;

/// A letter that is wider than this many ems, or moved further, isn't one.
const FAR: f32 = 8.0;

/// A glyph and its place, in pixels from where the line begins.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub font: u16,
    pub id: u16,
    pub x: f32,
    /// Up from the line.
    pub y: f32,
    pub step: f32,
    /// It stands for a letter all by itself, so it may not be empty.
    pub alone: bool,
}

/// What stays from one line to the next.
#[derive(Default)]
pub struct Kept {
    /// The first font with a letter that the window's hasn't, or what stands for it.
    chosen: HashMap<char, u16>,
    /// The rules of a font for a script and a direction (true: from the right).
    plans: HashMap<(u16, harfrust::Script, bool), ShapePlan>,
    buffer: Buffer,
}

#[cfg(test)]
impl Kept {
    pub fn font_of(&self, letter: char) -> Option<u16> {
        self.chosen.get(&letter).copied()
    }
}

/// What a line is laid out with. `at` is the font that is being asked: the one
/// to leave out if swash panics.
pub struct Shaper<'a> {
    pub found: &'a Found,
    pub first: u16,
    pub size: f32,
    pub kept: &'a mut Kept,
    pub at: &'a mut u16,
}

/// The letters of a line.
struct Letters {
    tokens: Vec<Token>,
    /// The same, as the rules want them.
    codes: Vec<u32>,
    levels: Vec<u8>,
    /// swash's name for the script, and HarfBuzz's.
    scripts: Vec<(Script, harfrust::Script)>,
}

/// Glyphs of one font, script and direction, from left to right.
struct Run {
    level: u8,
    glyphs: Range<usize>,
    step: f32,
}

impl Shaper<'_> {
    /// `s` laid out from the left, and how far it goes.
    pub fn line(&mut self, s: &str) -> (Vec<Placed>, f32) {
        let mut tokens: Vec<Token> = Vec::with_capacity(s.len());
        for ch in s.chars() {
            // A tab in a file's name is a space.
            let ch = if ch == '\t' { ' ' } else { ch };
            if let Some(whole) = tokens.last_mut().and_then(|t| Some((korean(t.ch, ch)?, t))) {
                (whole.1.ch, whole.1.info) = (whole.0, whole.0.properties().into());
                continue;
            }
            tokens.push(Token { ch, info: ch.properties().into(), ..Token::default() });
        }
        let levels = if s.is_ascii() { vec![0; tokens.len()] } else { levels(&tokens) };
        let seen = tokens.into_iter().zip(levels).filter(|(t, _)| !unseen(t.ch));
        let (tokens, levels): (Vec<Token>, Vec<u8>) = seen.unzip();
        let codes = tokens.iter().map(|t| t.ch as u32).collect();
        let line = Letters { codes, scripts: scripts(&tokens), tokens, levels };

        let mut glyphs: Vec<Placed> = Vec::with_capacity(line.tokens.len());
        let mut runs: Vec<Run> = Vec::new();
        let mut from = 0;
        while from < line.tokens.len() {
            let same = |i: usize| line.levels[i] == line.levels[from] && line.scripts[i] == line.scripts[from];
            let to = (from + 1..line.tokens.len()).find(|i| !same(*i)).unwrap_or(line.tokens.len());
            self.run(&line, from..to, &mut glyphs, &mut runs);
            from = to;
        }

        // From left to right: the runs by their levels.
        for level in 1..=2 {
            let mut i = 0;
            while i < runs.len() {
                let end = (i..runs.len()).find(|k| runs[*k].level < level).unwrap_or(runs.len());
                runs[i..end].reverse();
                i = end + 1;
            }
        }
        let mut out = Vec::with_capacity(glyphs.len());
        let mut pen = 0.0;
        for run in runs {
            out.extend(glyphs[run.glyphs].iter().map(|g| Placed { x: g.x + pen, ..*g }));
            pen += run.step;
        }
        (out, pen)
    }

    /// The glyphs of `part` of the line, which is of one direction and script.
    fn run(&mut self, line: &Letters, part: Range<usize>, glyphs: &mut Vec<Placed>, runs: &mut Vec<Run>) {
        // Letters and their marks come from one font: the fonts, and how far each goes.
        let own = line.tokens[part.clone()].iter().enumerate().map(|(i, t)| Token { offset: i as u32, len: 1, ..*t });
        let mut parser = Parser::new(line.scripts[part.start].0, own);
        let mut cluster = CharCluster::new();
        let mut fonts: Vec<(u16, usize)> = Vec::new();
        while parser.next(&mut cluster) {
            let (font, end) = (self.choose(&cluster), part.start + cluster.range().end as usize);
            match fonts.last_mut() {
                Some(last) if last.0 == font || end <= last.1 => last.1 = end.max(last.1),
                _ => fonts.push((font, end)),
            }
        }
        let mut from = part.start;
        for (font, to) in fonts {
            let began = glyphs.len();
            let face = self.found.slots.get(font as usize).and_then(|s| s.face());
            *self.at = font;
            let by_rules = face.and_then(|face| {
                // Whoever wrote the name chose the letters: if the rules stumble
                // over them, that is no reason to leave the font out.
                let work = || self.by_rules(face, font, line, from..to, glyphs);
                catch_unwind(AssertUnwindSafe(work)).ok()
            });
            let step = by_rules.unwrap_or_else(|| {
                if face.is_some() {
                    (self.kept.buffer, self.kept.plans) = Default::default();
                    glyphs.truncate(began);
                }
                self.one_by_one(face, font, line, from..to, glyphs)
            });
            runs.push(Run { level: line.levels[from], glyphs: began..glyphs.len(), step });
            from = to;
        }
    }

    /// `part` of the line as the font's own rules have it; how far it goes.
    fn by_rules(&mut self, face: &Face, font: u16, line: &Letters, part: Range<usize>, glyphs: &mut Vec<Placed>) -> f32 {
        const PLANS: usize = 64;
        #[cfg(test)]
        super::tests::stumble(&line.codes[part.clone()]);
        let (script, rtl) = (line.scripts[part.start].1, line.levels[part.start] % 2 == 1);
        let way = if rtl { Direction::RightToLeft } else { Direction::LeftToRight };
        if self.kept.plans.len() > PLANS {
            self.kept.plans.clear();
        }
        let new = || ShapePlan::new(&face.rules, way, Some(script), None, &[]);
        let plan = self.kept.plans.entry((font, script, rtl)).or_insert_with(new);
        let buffer = &mut self.kept.buffer;
        buffer.clear();
        buffer.push_codepoints(&line.codes[part.clone()]);
        // Arabic letters join those of another font. (What is before them: backwards.)
        let before: Vec<u32> = line.codes[..part.start].iter().rev().take(5).copied().collect();
        buffer.set_pre_context_codepoints(&before);
        buffer.set_post_context_codepoints(&line.codes[part.end..]);
        buffer.set_direction(way);
        buffer.set_script(Some(script));
        buffer.set_flags(BufferFlags::BEGINNING_OF_TEXT | BufferFlags::END_OF_TEXT | BufferFlags::REMOVE_DEFAULT_IGNORABLES);
        if harfrust::shape(&ShaperFont::new(&face.rules), buffer, ShapeOptions::new().plan(Some(plan))).is_err() {
            return self.one_by_one(Some(face), font, line, part, glyphs);
        }

        let by = self.size / face.em;
        let limit = FAR * self.size;
        let sane = |v: i32| Some(v as f32 * by).filter(|v| v.abs() <= limit).unwrap_or(0.0);
        let infos = buffer.glyph_infos();
        let mut pen = 0.0;
        for (i, (g, p)) in infos.iter().zip(buffer.glyph_positions()).enumerate() {
            let ch = line.tokens[part.start + g.cluster as usize].ch;
            let mut step = sane(p.x_advance).max(0.0);
            let missing = g.glyph_id == 0;
            if missing {
                step = self.size * if is_space(ch) { 0.5 } else { BOX_STEP };
            }
            if !(missing && is_space(ch)) {
                let shared = |k: usize| infos.get(k).is_some_and(|o| o.cluster == g.cluster);
                let alone = !shared(i.wrapping_sub(1)) && !shared(i + 1) && !is_space(ch) && !is_blank(ch);
                let font = if missing { BOX } else { font };
                glyphs.push(Placed { font, id: g.glyph_id as u16, x: pen + sane(p.x_offset), y: sane(p.y_offset), step, alone });
            }
            pen += step;
        }
        pen
    }

    /// `part` of the line letter by letter, without any rules: with the letters
    /// built in, or those of a `face` whose rules can't be used.
    fn one_by_one(&self, face: Option<&Face>, font: u16, line: &Letters, part: Range<usize>, glyphs: &mut Vec<Placed>) -> f32 {
        let of_face = face.map(|f| (f.font().charmap(), f.font().glyph_metrics(&f.coords).scale(self.size)));
        let rtl = line.levels[part.start] % 2 == 1;
        let mut pen = 0.0;
        for i in 0..part.len() {
            let t = &line.tokens[if rtl { part.end - 1 - i } else { part.start + i }];
            if !counts(t.ch) {
                continue;
            }
            let ch = Some(t.ch).filter(|_| rtl).and_then(|c| c.mirror()).unwrap_or(t.ch);
            let id = match &of_face {
                Some((map, _)) => Some(map.map(ch)).filter(|id| *id != 0),
                None => letters::place(ch).filter(|_| font == BUILT_IN),
            };
            let step = match (id, &of_face) {
                (Some(id), Some((_, wide))) => wide.advance_width(id).clamp(0.0, FAR * self.size),
                (Some(_), None) => self.size / letters::EM * letters::STEP,
                (None, _) => self.size * if is_space(ch) { 0.5 } else { BOX_STEP },
            };
            if id.is_some() || !is_space(ch) {
                let font = if id.is_some() { font } else { BOX };
                glyphs.push(Placed { font, id: id.unwrap_or(0), x: pen, y: 0.0, step, alone: !is_space(ch) });
            }
            pen += step;
        }
        pen
    }

    /// The font for a letter and its marks: the first that has all of them, else
    /// the first with the letter; else the letters built in, or the box.
    fn choose(&mut self, cluster: &CharCluster) -> u16 {
        if cluster.chars().iter().any(|c| c.ch.is_control()) {
            return BOX;
        }
        if self.has_all(self.first, cluster) {
            return self.first;
        }
        let mut needed = cluster.chars().iter().map(|c| c.ch).filter(|c| counts(*c));
        let Some(base) = needed.next() else { return BOX };
        // Asked once for each letter: a font has to be opened for the answer.
        let fonts = self.found.slots.len() as u16;
        let first = self.kept.chosen.get(&base).copied().unwrap_or_else(|| {
            let font = (0..fonts).find(|f| self.has(*f, base));
            let font = font.unwrap_or(if letters::place(base).is_some() { BUILT_IN } else { BOX });
            self.kept.chosen.insert(base, font);
            font
        });
        if first >= BUILT_IN || needed.next().is_none() {
            return first;
        }
        let whole = (first..fonts).find(|f| self.has(*f, base) && self.has_all(*f, cluster));
        whole.unwrap_or_else(|| if self.has(self.first, base) { self.first } else { first })
    }

    fn has(&mut self, font: u16, letter: char) -> bool {
        let Some(slot) = self.found.slots.get(font as usize).filter(|s| s.may_have(letter)) else { return false };
        let Some(face) = slot.face() else { return false };
        *self.at = font;
        face.font().charmap().map(letter) != 0
    }

    /// Whether `font` has all of the cluster, as it is written or put together
    /// or taken apart (an e and its accent).
    fn has_all(&mut self, font: u16, cluster: &CharCluster) -> bool {
        let Some(face) = self.found.slots.get(font as usize).and_then(|s| s.face()) else { return false };
        *self.at = font;
        let map = face.font().charmap();
        if cluster.chars().iter().all(|c| !counts(c.ch) || map.map(c.ch) != 0) {
            return true;
        }
        let mut c = *cluster;
        c.map(|ch| map.map(ch));
        cluster.chars().len() > 1 && c.mapped_chars().iter().all(|c| !counts(c.ch) || c.glyph_id != 0)
    }
}

/// Whether a font must have this letter: it needn't have a joiner, say.
/// A control character is shown as a box, so that no name hides one.
fn counts(c: char) -> bool {
    let sign = matches!(c, '\u{34f}' | '\u{180b}'..='\u{180f}' | '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}');
    c.is_ascii_graphic() || c.is_control() || !sign && c.properties().category() != Category::Format
}

fn is_space(c: char) -> bool {
    c == ' ' || !c.is_ascii() && c.properties().category() == Category::SpaceSeparator
}

/// Marks for the direction and the like: nothing of them is seen.
fn unseen(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

/// Two Korean letters that are one: macOS writes names in single letters, and
/// swash doesn't put them together.
fn korean(a: char, b: char) -> Option<char> {
    let (a, b) = (a as u32, b as u32);
    let whole = match (a, b) {
        (0x1100..=0x1112, 0x1161..=0x1175) => 0xac00 + ((a - 0x1100) * 21 + b - 0x1161) * 28,
        (0xac00..=0xd7a3, 0x11a8..=0x11c2) if (a - 0xac00) % 28 == 0 => a + b - 0x11a7,
        _ => return None,
    };
    char::from_u32(whole)
}

/// Letters whose glyph is empty in a sound font.
fn is_blank(c: char) -> bool {
    matches!(c, '\u{34f}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{180e}' | '\u{200c}' | '\u{200d}' | '\u{2800}' | '\u{3164}' | '\u{ffa0}' | '\u{fe00}'..='\u{fe0f}')
}

/// The script each letter is set in: a mark or a space has its neighbour's.
fn scripts(tokens: &[Token]) -> Vec<(Script, harfrust::Script)> {
    let own = |t: &Token| {
        let script = Some(t.info.script()).filter(|s| !matches!(s, Script::Common | Script::Inherited | Script::Unknown));
        Some((script?, harfrust::unicode::script(t.ch as u32)))
    };
    let mut last = tokens.iter().find_map(own).unwrap_or((Script::Latin, harfrust::Script::LATIN));
    tokens
        .iter()
        .map(|t| {
            last = own(t).unwrap_or(last);
            last
        })
        .collect()
}

/// The direction of each letter in a line that runs from the left: 0 from the
/// left, 1 from the right, 2 a number in a part that runs from the right. The
/// Unicode algorithm (UAX 9) without what embeds one direction in another:
/// those characters count for nothing.
fn levels(tokens: &[Token]) -> Vec<u8> {
    use BidiClass::*;
    let mut class: Vec<BidiClass> = tokens.iter().map(|t| t.info.bidi_class()).collect();
    if !class.iter().any(|c| matches!(c, R | AL | AN)) {
        return vec![0; class.len()];
    }
    // W1 to W3: a mark is as its letter; digits after Arabic letters are Arabic.
    let (mut before, mut strong) = (L, L);
    for c in &mut class {
        *c = match *c {
            NSM => before,
            EN if strong == AL => AN,
            LRE | LRO | RLE | RLO | PDF | LRI | RLI | FSI | PDI | B | S => BN,
            other => other,
        };
        before = *c;
        if matches!(before, L | R | AL) {
            strong = before;
        }
    }
    // W4 to W7: what stands between digits, or by them, belongs to them.
    for i in 1..class.len().saturating_sub(1) {
        let (a, b) = (class[i - 1], class[i + 1]);
        if a == b && (class[i] == CS && matches!(a, EN | AN) || class[i] == ES && a == EN) {
            class[i] = a;
        }
    }
    let mut i = 0;
    while i < class.len() {
        let end = (i..class.len()).find(|k| class[*k] != ET).unwrap_or(class.len());
        if end > i && (i > 0 && class[i - 1] == EN || class.get(end) == Some(&EN)) {
            class[i..end].fill(EN);
        }
        i = end + 1;
    }
    let mut strong = L;
    for c in &mut class {
        match *c {
            L => strong = L,
            R | AL => {
                strong = R;
                *c = R;
            }
            EN if strong == L => *c = L,
            _ => {}
        }
    }
    let side = |c: BidiClass| match c {
        L => Some(L),
        R | EN | AN => Some(R),
        _ => None,
    };
    // N0: a pair of brackets runs as the line if something in it does, else as
    // what is in it, if what comes before it runs that way too.
    let mut open: Vec<(usize, char)> = Vec::new();
    let mut pairs = Vec::new();
    for (i, t) in tokens.iter().enumerate().filter(|(i, _)| class[*i] == ON) {
        match t.ch.bracket_type() {
            BracketType::Open(close) if open.len() < 63 => open.push((i, close)),
            BracketType::Close(_) => {
                if let Some(at) = open.iter().rposition(|(_, close)| *close == t.ch) {
                    pairs.push((open[at].0, i));
                    open.truncate(at);
                }
            }
            _ => {}
        }
    }
    pairs.sort_unstable();
    for (from, to) in pairs {
        let within = |d: BidiClass| class[from + 1..to].iter().any(|c| side(*c) == Some(d));
        let before = class[..from].iter().rev().find_map(|c| side(*c)).unwrap_or(L);
        let runs = if within(L) { L } else if within(R) { before } else { continue };
        (class[from], class[to]) = (runs, runs);
    }
    // N1 and N2: the rest runs as what is on both sides of it, or as the line.
    let mut i = 0;
    while i < class.len() {
        let end = (i..class.len()).find(|k| side(class[*k]).is_some()).unwrap_or(class.len());
        if end > i {
            let left = if i > 0 { side(class[i - 1]) } else { Some(L) };
            let right = if end < class.len() { side(class[end]) } else { Some(L) };
            class[i..end].fill(if left == right { left.unwrap_or(L) } else { L });
        }
        i = end + 1;
    }
    let level = |c: BidiClass| match c {
        R => 1,
        EN | AN => 2,
        _ => 0,
    };
    class.into_iter().map(level).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The levels of a line in which capitals stand for Hebrew letters.
    fn levels_of(s: &str) -> String {
        let hebrew = |c: char| if c.is_ascii_uppercase() { char::from_u32(0x5d0 + c as u32 - 'A' as u32).unwrap() } else { c };
        let token = |c: char| Token { ch: c, info: c.properties().into(), ..Token::default() };
        let tokens: Vec<Token> = s.chars().map(|c| token(hebrew(c))).collect();
        levels(&tokens).iter().map(|l| char::from(b'0' + l)).collect()
    }

    #[test]
    fn korean_letters() {
        let all = |s: &str| {
            s.chars().fold(Vec::<char>::new(), |mut out, c| {
                match out.last().and_then(|l| korean(*l, c)) {
                    Some(whole) => *out.last_mut().unwrap() = whole,
                    None => out.push(c),
                }
                out
            })
        };
        assert_eq!(all("\u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af}.x"), all("\u{d55c}\u{ae00}.x"));
        // One too many, and letters out of order.
        assert_eq!(all("\u{d55c}\u{11ab}\u{1161}").len(), 3);
    }

    #[test]
    fn directions() {
        assert_eq!(levels_of("abc 12"), "000000");
        assert_eq!(levels_of("ABC"), "111");
        assert_eq!(levels_of("ab CD ef"), "00011000");
        // Neutral ones between two words from the right run with them, those at the edge with the line.
        assert_eq!(levels_of("AB CD.jpg"), "111110000");
        assert_eq!(levels_of("AB 12"), "11122");
        assert_eq!(levels_of("AB 1,234.5 C"), "111222222211");
        assert_eq!(levels_of("AB 12% C"), "11122211");
        assert_eq!(levels_of("(AB)"), "0110");
        assert_eq!(levels_of("AB (3).png"), "1111210000");
        assert_eq!(levels_of("AB (c) D"), "11000001");
        assert_eq!(levels_of("AB ([C]) d(E)"), "1111111100010");
        assert_eq!(levels_of("AB )(C] d"), "111111000");
        // Arabic letters, their digits, and European digits after them.
        assert_eq!(levels_of("\u{627}\u{628} 12 \u{661}\u{662}"), "11122122");
        assert_eq!(levels_of("\u{627}\u{64b}b"), "110");
        assert_eq!(levels_of(""), "");
    }
}
