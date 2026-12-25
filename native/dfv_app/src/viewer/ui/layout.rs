//! Where the controls go: down a column, the nodes of a line beside each other
//! and those of a group within its frame.
//!
//! A line that is too narrow first narrows what can be (a drop-down, a slider,
//! words that `grow`), then goes on below, so that a panel with big words in a
//! column of the usual width still shows everything. Only what is wider than
//! the whole column by itself is cut.

use super::edit::{follow, shown};
use super::focus::let_go_lost;
use super::style::Style;
use super::{Control, Letters, Node, Tree};
use crate::viewer::render::Rect;

/// Lengths at 96 dpi. Around the column (the scroll bar goes into the right
/// margin); between groups; between lines; between the nodes of a line.
pub const MARGIN: f64 = 10.0;
const GROUP_GAP: f64 = 10.0;
const LINE_GAP: f64 = 6.0;
const NODE_GAP: f64 = 6.0;
/// Behind a tick or a radio: the next one's box isn't mistaken for this one's.
const AFTER_TICK: f64 = 12.0;
/// From a group's frame to what is in it.
const FRAME_X: f64 = 11.0;
const FRAME_Y: f64 = 10.0;
/// From the edge of a button and of a field to its words, and the room for a
/// field's arrows at its right end.
pub const BUTTON_PAD: f64 = 10.0;
pub const FIELD_PAD: f64 = 6.0;
pub const ARROWS: f64 = 18.0;
/// From a tick's box to its words, and above and below these and a group's.
pub const TICK_GAP: f64 = 6.0;
pub const TITLE_PAD: f64 = 2.0;
/// From a tick and its words to the keyboard's frame around them.
pub const RING: f64 = 3.0;
/// How narrow a drop-down can get, and a slider and a progress bar, which like
/// to be `BAR` wide when they needn't `grow`.
const COMBO_LEAST: f64 = 80.0;
const BAR_LEAST: f64 = 60.0;
const BAR: f64 = 120.0;

/// The side of a tick's box, and the width of a radio's ring.
pub fn box_side(style: &Style, letters: &dyn Letters) -> i32 {
    (letters.height() - style.px(2.0)).max(1)
}

/// Give every node its rectangle in a column as wide as `area`, and the tree
/// its height.
pub fn place(tree: &mut Tree, area: Rect, style: &Style, letters: &dyn Letters) {
    let mut inside = vec![Vec::new(); tree.nodes.len() + 1];
    for i in 0..tree.nodes.len() {
        inside[tree.group_of(i).map_or(0, |g| g + 1)].push(i);
        (tree.nodes[i].rect, tree.nodes[i].hit) = Default::default();
    }
    let m = style.px(MARGIN);
    let mut p = Placer { nodes: &mut tree.nodes, inside, style, letters };
    let end = p.column(0, area.x + m, area.y + m, (area.w - 2 * m).max(0));
    tree.view = Rect { w: area.w.max(0), h: area.h.max(0), ..area };
    tree.height = end + m - area.y;
    tree.scroll_to(tree.scroll);
    let_go_lost(tree);
    follow(tree, style, letters);
}

/// `words` in lines of at most `width` pixels: broken where they say so, at
/// spaces, and within a word (a file's name) that is too long for a line.
pub fn wrap<'a>(letters: &dyn Letters, words: &'a str, width: i32) -> Vec<&'a str> {
    let mut out = Vec::new();
    for line in words.split('\n') {
        let mut rest = line;
        while width > 0 && letters.width(rest) > width {
            // The longest start that fits: `ends[n]` is after n + 1 letters.
            let ends: Vec<usize> = rest.char_indices().skip(1).map(|(at, _)| at).collect();
            let fits = ends.partition_point(|&end| letters.width(&rest[..end]) <= width);
            let Some(&end) = ends.get(fits.saturating_sub(1)) else { break };
            let space = rest[..end].rfind(' ').filter(|&at| at > 0 && !rest[end..].starts_with(' '));
            let (start, more) = rest.split_at(space.unwrap_or(end));
            out.push(start.trim_end());
            rest = more.trim_start();
            if rest.is_empty() {
                break;
            }
        }
        if !rest.is_empty() || line.is_empty() {
            out.push(rest);
        }
    }
    out
}

struct Placer<'a> {
    nodes: &'a mut [Node],
    /// What is in each group (at its place + 1), and in none (at 0).
    inside: Vec<Vec<usize>>,
    style: &'a Style,
    letters: &'a dyn Letters,
}

impl Placer<'_> {
    fn px(&self, logical: f64) -> i32 {
        self.style.px(logical)
    }

    /// Everything in `inside[of]`, from `top` down in a column at `x`, `w` wide.
    /// Gives where it ends.
    fn column(&mut self, of: usize, x: i32, top: i32, w: i32) -> i32 {
        let all = std::mem::take(&mut self.inside[of]);
        let group = |p: &Self, i: usize| matches!(p.nodes[i].control, Control::Group { .. });
        let mut y = top;
        let mut before = None;
        let mut rest = &all[..];
        while let Some(&first) = rest.first() {
            let is_group = group(self, first);
            let more = rest[1..].iter().take_while(|&&i| !is_group && self.nodes[i].beside && !group(self, i)).count();
            let (line, below) = rest.split_at(1 + more);
            rest = below;
            let line: Vec<usize> = line.iter().copied().filter(|&i| self.nodes[i].shown).collect();
            if line.is_empty() {
                continue;
            }
            if let Some(was_group) = before.replace(is_group) {
                y += self.px(if is_group || was_group { GROUP_GAP } else { LINE_GAP });
            }
            y = if is_group { self.group(first, x, y, w) } else { self.flow(&line, x, y, w) };
        }
        y
    }

    fn group(&mut self, i: usize, x: i32, y: i32, w: i32) -> i32 {
        let hit = Rect { x, y, w: self.width(i).0.min(w), h: self.height(i, w) };
        let (side, pad) = (self.px(FRAME_X), self.px(FRAME_Y));
        let end = self.column(i + 1, x + side, y + hit.h + pad, (w - 2 * side).max(0)) + pad;
        self.nodes[i].hit = hit;
        self.nodes[i].rect = Rect { x, y, w, h: end - y };
        end
    }

    /// The nodes of one line, on as many as they need.
    fn flow(&mut self, nodes: &[usize], x: i32, mut y: i32, w: i32) -> i32 {
        let widths: Vec<(i32, i32)> = nodes.iter().map(|&i| self.width(i)).collect();
        let label = |p: &Self, k: usize| p.nodes[nodes[k]].control == Control::Label;
        let mut from = 0;
        while from < nodes.len() {
            // (What only pushes the next one away has no line for itself.)
            let first = (from..nodes.len()).find(|&k| !self.pushes(nodes[k])).unwrap_or(from);
            let mut to = first + 1;
            let mut used = widths[first].1;
            while to < nodes.len() {
                let more = self.gap(nodes[to - 1]) + widths[to].1;
                if widths[to].1 > 0 && used + more > w {
                    break;
                }
                used += more;
                to += 1;
            }
            // What pushes goes below with what it pushes, and words with the control
            // they stand before.
            if to < nodes.len() {
                let end = to;
                while to - first > 1 && self.pushes(nodes[to - 1]) {
                    to -= 1;
                }
                if to == end && to - first > 1 && label(self, to - 1) && !label(self, to) {
                    to -= 1;
                }
            }
            y += if from > 0 { self.px(LINE_GAP) } else { 0 };
            y = self.line(&nodes[from..to], &widths[from..to], x, y, w);
            from = to;
        }
        y
    }

    /// Whether node `i` is there only to push the next one away.
    fn pushes(&self, i: usize) -> bool {
        self.nodes[i].control == Control::Label && self.nodes[i].words.is_empty()
    }

    /// The room behind node `i`, before the next on its line.
    fn gap(&self, i: usize) -> i32 {
        match self.nodes[i].control {
            _ if self.pushes(i) => 0,
            Control::Tick { .. } | Control::Radio { .. } => self.px(AFTER_TICK),
            _ => self.px(NODE_GAP),
        }
    }

    fn line(&mut self, nodes: &[usize], widths: &[(i32, i32)], mut x: i32, y: i32, w: i32) -> i32 {
        let mut wide: Vec<i32> = widths.iter().map(|&(want, _)| want).collect();
        let gaps: i32 = nodes[..nodes.len() - 1].iter().map(|&i| self.gap(i)).sum();
        let mut room = w - gaps - wide.iter().sum::<i32>();
        for (wide, (_, least)) in wide.iter_mut().zip(widths) {
            let less = (*wide - least).min(-room).max(0);
            *wide -= less;
            room += less;
        }
        // Those that grow share what is left so that they are equally wide,
        // but for one that wants more than its share.
        let mut grow: Vec<usize> = (0..nodes.len()).filter(|&k| self.nodes[nodes[k]].grow).collect();
        let mut pool = room.max(0) + grow.iter().map(|&k| wide[k]).sum::<i32>();
        while let Some(at) = grow.iter().position(|&k| wide[k] > pool / grow.len() as i32) {
            pool -= wide[grow.remove(at)];
        }
        let n = grow.len() as i32;
        for (at, &k) in grow.iter().enumerate() {
            wide[k] = pool / n + (at as i32 >= n - pool % n) as i32;
        }
        let sizes: Vec<(i32, i32)> = nodes.iter().zip(&wide).map(|(&i, &wide)| (wide.min(w), self.height(i, wide.min(w)))).collect();
        let h = sizes.iter().map(|s| s.1).max().unwrap_or(0);
        for (&i, &(w, own)) in nodes.iter().zip(&sizes) {
            let r = Rect { x, y: y + (h - own) / 2, w, h: own };
            (self.nodes[i].rect, self.nodes[i].hit) = (r, r);
            x += w + self.gap(i);
        }
        y + h
    }

    /// How wide node `i` wants to be, and how narrow it can be made.
    fn width(&self, i: usize) -> (i32, i32) {
        let n = &self.nodes[i];
        let wide = |s: &str| self.letters.width(s);
        let field = self.px(2.0 * FIELD_PAD + ARROWS);
        let fixed = |w: i32| (w, w);
        let narrows = |w: i32, least: f64| (w, w.min(self.px(least)));
        let words = wide(&n.words);
        let ticked = box_side(self.style, self.letters) + if words > 0 { self.px(TICK_GAP) + words } else { 0 };
        match &n.control {
            Control::Label if n.words.is_empty() => (0, 0),
            Control::Label => {
                let want = n.words.split('\n').map(wide).max().unwrap_or(0);
                (want, if n.grow { n.words.split_whitespace().map(wide).max().unwrap_or(0) } else { want })
            }
            Control::Button => fixed((words + 2 * self.px(BUTTON_PAD)).max(self.field())),
            Control::Tick { .. } | Control::Radio { .. } | Control::Group { on: Some(_) } => fixed(ticked),
            Control::Group { on: None } => fixed(words),
            Control::Combo { items, .. } => {
                narrows(items.iter().map(|s| wide(s)).max().unwrap_or(0) + field, COMBO_LEAST)
            }
            Control::Field { digits, .. } => fixed(wide(&"0".repeat(*digits as usize)) + 2 * self.px(FIELD_PAD)),
            Control::Number { min, max, decimals, suffix, .. } => {
                let of = |v: f64| wide(&(shown(v, *decimals) + suffix));
                fixed(of(*min).max(of(*max)) + field)
            }
            Control::Slider { .. } | Control::Progress { .. } => narrows(self.px(BAR), BAR_LEAST),
        }
    }

    /// The height of a button and of a field: 23 at 96 dpi, as the toolbar's.
    fn field(&self) -> i32 {
        self.letters.height() + 2 * self.px(4.0)
    }

    /// How high node `i` is when it is `w` wide; of a group, its words.
    fn height(&self, i: usize, w: i32) -> i32 {
        let lines = |w: i32| self.letters.height() * wrap(self.letters, &self.nodes[i].words, w).len() as i32;
        match self.nodes[i].control {
            Control::Label => lines(w),
            Control::Group { on: None } => lines(w) + 2 * self.px(TITLE_PAD),
            Control::Tick { .. } | Control::Radio { .. } | Control::Group { on: Some(_) } => {
                lines(w - box_side(self.style, self.letters) - self.px(TICK_GAP)) + 2 * self.px(TITLE_PAD)
            }
            Control::Progress { .. } => self.px(12.0),
            Control::Button | Control::Combo { .. } | Control::Field { .. } | Control::Number { .. } | Control::Slider { .. } => self.field(),
        }
    }
}
