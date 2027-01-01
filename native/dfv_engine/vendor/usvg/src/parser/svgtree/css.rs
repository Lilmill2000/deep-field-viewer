// DFV CHANGE (new file): CSS, in the place of simplecss. That crate took the square of the length
// of a style attribute or sheet, a power of the depth of the file for a selector with many parts,
// and one copy of a rule's declarations for each of its selectors; and it lost what came after a
// value with brackets in brackets, as draw.io writes them. Here also: a value that can't be read
// leaves the one before it standing, as in browsers; `var()`, `light-dark()`, `:root`, and the
// attribute selectors `^=`, `$=` and `*=`.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::str::FromStr;

use roxmltree::{Error, Node, StringStorage};
use svgtypes::FontShorthand;

use super::{AId, Document, NodeId};
use crate::dfv::{spend, takes, within};

/// `name: value !important`
#[derive(Clone, Copy, PartialEq, Debug)]
struct Declaration<'a> {
    name: &'a str,
    value: &'a str,
    important: bool,
}

/// Where the first byte at or after `at` is that is `stop` and in no string, comment or brackets;
/// the end of the text if there is none.
fn until(text: &str, mut at: usize, stop: impl Fn(u8) -> bool) -> usize {
    let bytes = text.as_bytes();
    let mut deep = 0u32;
    while at < bytes.len() {
        let b = bytes[at];
        if deep == 0 && stop(b) {
            return at;
        }
        match b {
            b'\\' => at += 1,
            b'"' | b'\'' => {
                at += 1;
                // (A string that isn't closed ends with its line.)
                while at < bytes.len() && bytes[at] != b && bytes[at] != b'\n' {
                    at += 1 + usize::from(bytes[at] == b'\\');
                }
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                at = after_comment(text, at) - 1;
            }
            b'(' | b'[' | b'{' => {
                deep += 1;
                // (An address without quotes is no text to look at.)
                if b == b'(' && at >= 3 && bytes[at - 3..at].eq_ignore_ascii_case(b"url") {
                    let start = at + 1 + bytes[at + 1..].iter().take_while(|b| b.is_ascii_whitespace()).count();
                    if !matches!(bytes.get(start), Some(b'"' | b'\'')) {
                        at = start + bytes[start..].iter().take_while(|&&b| b != b')').count() - 1;
                    }
                }
            }
            b')' | b']' | b'}' => deep = deep.saturating_sub(1),
            _ => {}
        }
        at += 1;
    }
    bytes.len()
}

/// Where the text goes on after the comment that starts at `at`.
fn after_comment(text: &str, at: usize) -> usize {
    text.as_bytes()[at + 2..].windows(2).position(|w| w == b"*/").map_or(text.len(), |i| at + 2 + i + 2)
}

/// The text without the spaces and comments at both of its ends.
fn trimmed(mut text: &str) -> &str {
    loop {
        text = text.trim_start();
        if !text.starts_with("/*") {
            break;
        }
        text = &text[after_comment(text, 0)..];
    }
    loop {
        text = text.trim_end();
        match text.ends_with("*/").then(|| text.rfind("/*")).flatten() {
            Some(at) if at + 4 <= text.len() => text = &text[..at],
            _ => return text,
        }
    }
}

fn is_name(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b >= 0x80)
}

/// The declarations of a `style` attribute or of a rule. One that is wrong is left out.
fn declarations(text: &str) -> impl Iterator<Item = Declaration<'_>> {
    let mut rest = Some(text);
    std::iter::from_fn(move || {
        while let Some(text) = rest {
            let end = until(text, 0, |b| b == b';');
            rest = text.get(end + 1..);
            let one = trimmed(&text[..end]);
            // (https://snook.ca/archives/html_and_css/targetting_ie7)
            let one = one.strip_prefix('*').unwrap_or(one);
            let Some((name, value)) = one.split_once(':') else { continue };
            let (name, mut value) = (trimmed(name), trimmed(value));
            let mut important = false;
            if let Some((before, word)) = value.rsplit_once('!') {
                if trimmed(word).eq_ignore_ascii_case("important") {
                    (value, important) = (trimmed(before), true);
                }
            }
            if is_name(name) && !value.is_empty() {
                return Some(Declaration { name, value, important });
            }
        }
        None
    })
}

/// A declaration as attributes: `font` and `marker` stand for several.
#[derive(Clone)]
pub(super) struct Property<'input> {
    pub name: AId,
    pub value: StringStorage<'input>,
    pub important: bool,
}

/// What a `style` attribute or the declarations of a rule say, but for its `--name: value`.
fn properties<'a, 'input>(
    text: &'a str,
    storage: fn(&'a str) -> StringStorage<'input>,
    mut push: impl FnMut(Property<'input>),
) {
    for Declaration { name, value, important } in declarations(text) {
        spend(u64::from(value.len() > 512) + value.len() as u64 / 4096);
        let mut push = |name, value| push(Property { name, value, important });
        let lower = name.to_ascii_lowercase();
        match lower.as_str() {
            "marker" => {
                for name in [AId::MarkerStart, AId::MarkerMid, AId::MarkerEnd] {
                    push(name, storage(value));
                }
            }
            "font" => {
                let Ok(font) = FontShorthand::from_str(value) else {
                    log::warn!("Failed to parse {} value: '{}'", AId::Font, value);
                    continue;
                };
                // First we need to reset all values to their default.
                for (name, value) in [
                    (AId::FontStyle, "normal"),
                    (AId::FontVariant, "normal"),
                    (AId::FontWeight, "normal"),
                    (AId::FontStretch, "normal"),
                    (AId::LineHeight, "normal"),
                    (AId::FontSizeAdjust, "none"),
                    (AId::FontKerning, "auto"),
                    (AId::FontVariantCaps, "normal"),
                    (AId::FontVariantLigatures, "normal"),
                    (AId::FontVariantNumeric, "normal"),
                    (AId::FontVariantEastAsian, "normal"),
                    (AId::FontVariantPosition, "normal"),
                ] {
                    push(name, StringStorage::Borrowed(value));
                }
                // Then, we set the properties that have been declared.
                for (name, value) in [
                    (AId::FontStretch, font.font_stretch),
                    (AId::FontWeight, font.font_weight),
                    (AId::FontVariant, font.font_variant),
                    (AId::FontStyle, font.font_style),
                    (AId::FontSize, Some(font.font_size)),
                    (AId::FontFamily, Some(font.font_family)),
                ] {
                    if let Some(value) = value {
                        push(name, storage(value));
                    }
                }
            }
            // Parse only the presentation attributes.
            lower => match AId::from_str(lower) {
                Some(name) if name.is_presentation() => push(name, storage(value)),
                _ => {}
            },
        }
    }
}

/// The `--name: value` of a `style` attribute or of a rule.
fn vars(text: &str) -> HashMap<String, String> {
    if !text.contains("--") {
        return HashMap::new();
    }
    let vars = declarations(text).filter(|d| d.name.starts_with("--"));
    vars.map(|d| (d.name.to_string(), d.value.to_string())).collect()
}

/// How the element of one part of a selector lies to that of the part before it.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Join {
    /// `a b`
    Inside,
    /// `a > b`
    Child,
    /// `a + b`
    Next,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Test<'a> {
    Class(&'a str),
    /// An attribute, how it is compared, and with what.
    Attribute(&'a str, Compare, &'a str),
    FirstChild,
    Root,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Compare {
    Exists,
    Is,
    HasWord,
    IsLanguage,
    Starts,
    Ends,
    Has,
}

/// What stands between two joins: `rect.a:first-child`.
#[derive(Clone, PartialEq, Debug, Default)]
struct Part<'a> {
    name: Option<&'a str>,
    tests: Vec<Test<'a>>,
}

impl<'a> Part<'a> {
    /// None: it can't match anything here, or it is wrong.
    fn new(text: &'a str) -> Option<Part<'a>> {
        fn name<'a>(text: &mut &'a str) -> Option<&'a str> {
            let long = text.bytes().take_while(|&b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b >= 0x80).count();
            let (name, rest) = text.split_at(long);
            *text = rest;
            (long > 0).then_some(name)
        }
        let mut rest = text;
        let mut part = Part::default();
        match rest.strip_prefix('*') {
            Some(after) => rest = after,
            None => part.name = name(&mut rest),
        }
        while let Some(kind) = rest.chars().next() {
            rest = &rest[kind.len_utf8()..];
            part.tests.push(match kind {
                '.' => Test::Class(name(&mut rest)?),
                '#' => Test::Attribute("id", Compare::Is, name(&mut rest)?),
                ':' => match name(&mut rest)? {
                    "first-child" => Test::FirstChild,
                    "root" => Test::Root,
                    _ => return None,
                },
                '[' => {
                    let end = until(rest, 0, |b| b == b']');
                    let inside = rest[..end].trim();
                    rest = rest.get(end + 1..)?;
                    match inside.split_once('=') {
                        None => Test::Attribute(is_name(inside).then_some(inside)?, Compare::Exists, ""),
                        Some((name, value)) => {
                            let (name, how) = match name.as_bytes().last()? {
                                b'~' => (&name[..name.len() - 1], Compare::HasWord),
                                b'|' => (&name[..name.len() - 1], Compare::IsLanguage),
                                b'^' => (&name[..name.len() - 1], Compare::Starts),
                                b'$' => (&name[..name.len() - 1], Compare::Ends),
                                b'*' => (&name[..name.len() - 1], Compare::Has),
                                _ => (name, Compare::Is),
                            };
                            let (name, value) = (name.trim(), value.trim());
                            let quoted = |q| value.strip_prefix(q).and_then(|v: &str| v.strip_suffix(q));
                            let value = quoted('"').or_else(|| quoted('\'')).unwrap_or(value);
                            if value.is_empty() && how != Compare::Is {
                                return None;
                            }
                            Test::Attribute(is_name(name).then_some(name)?, how, value)
                        }
                    }
                }
                _ => return None,
            });
        }
        part.tests.shrink_to_fit();
        (part.name.is_some() || !part.tests.is_empty() || text == "*").then_some(part)
    }

    fn matches(&self, node: Node) -> bool {
        self.name.is_none_or(|name| node.tag_name().name() == name)
            && self.tests.iter().all(|test| match *test {
                Test::Class(class) => node.attribute("class").is_some_and(|all| all.split_ascii_whitespace().any(|one| one == class)),
                Test::Attribute(name, how, value) => node.attribute(name).is_some_and(|is| match how {
                    Compare::Exists => true,
                    Compare::Is => is == value,
                    Compare::HasWord => is.split_ascii_whitespace().any(|one| one == value),
                    Compare::IsLanguage => is.strip_prefix(value).is_some_and(|rest| rest.is_empty() || rest.starts_with('-')),
                    Compare::Starts => is.starts_with(value),
                    Compare::Ends => is.ends_with(value),
                    Compare::Has => is.contains(value),
                }),
                Test::FirstChild => node.prev_sibling_element().is_none(),
                Test::Root => node.parent_element().is_none(),
            })
    }
}

/// `a b > c`, the last part first, each with its join to the one before it.
#[derive(Clone, PartialEq, Debug)]
struct Selector<'a>(Vec<(Part<'a>, Join)>);

/// What came of the parts before one.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Found {
    Yes,
    /// Not here; another element of the same kind may do.
    NotHere,
    /// No sibling will do; an element further out may.
    NotAtThisLevel,
    /// No element further out will do either.
    Nowhere,
}

impl<'a> Selector<'a> {
    fn new(text: &'a str) -> Option<Selector<'a>> {
        /// (`at` calls itself for each.)
        const MOST_PARTS: usize = 256;
        let mut parts = Vec::new();
        let (mut rest, mut join) = (trimmed(text), Join::Inside);
        loop {
            let end = until(rest, 0, |b| b.is_ascii_whitespace() || matches!(b, b'>' | b'+' | b'~' | b'/'));
            if parts.len() == MOST_PARTS {
                return None;
            }
            parts.push((Part::new(&rest[..end])?, join));
            rest = trimmed(&rest[end..]);
            let Some(next) = rest.chars().next() else { break };
            join = match next {
                '>' => Join::Child,
                '+' => Join::Next,
                '~' => return None,
                _ => Join::Inside,
            };
            if join != Join::Inside {
                rest = trimmed(&rest[1..]);
            }
        }
        parts.reverse();
        parts.shrink_to_fit();
        Some(Selector(parts))
    }

    /// Ids, then classes and attributes, then names (https://www.w3.org/TR/selectors/#specificity).
    fn weight(&self) -> u32 {
        let (mut ids, mut tests, mut names) = (0, 0, 0);
        for (part, _) in &self.0 {
            let of_ids = part.tests.iter().filter(|t| matches!(t, Test::Attribute("id", ..))).count();
            ids += of_ids;
            tests += part.tests.len() - of_ids;
            names += usize::from(part.name.is_some());
        }
        [ids, tests, names].iter().fold(0, |all, &n| all << 8 | n.min(255) as u32)
    }

    /// Whether the parts from the one at `i` on match, that one at `node`, as browsers look for
    /// it: no element is tried twice for a part in vain, however many parts there are.
    fn at(&self, i: usize, node: Node, steps: &mut u64) -> Found {
        *steps += 1;
        let (part, join) = &self.0[i];
        if !part.matches(node) {
            return Found::NotHere;
        }
        if i + 1 == self.0.len() {
            return Found::Yes;
        }
        let mut node = node;
        loop {
            let next = if *join == Join::Next { node.prev_sibling_element() } else { node.parent_element() };
            node = match next {
                Some(node) => node,
                None if *join == Join::Next => return Found::NotAtThisLevel,
                None => return Found::Nowhere,
            };
            match (self.at(i + 1, node, steps), join) {
                (found @ (Found::Yes | Found::Nowhere), _) | (found, Join::Next) => return found,
                (_, Join::Child) => return Found::NotAtThisLevel,
                (_, Join::Inside) => {}
            }
        }
    }
}

struct Rule<'a> {
    selector: Selector<'a>,
    block: u32,
}

/// The declarations of a rule, for all of its selectors.
struct Block {
    properties: Vec<Property<'static>>,
    vars: HashMap<String, String>,
}

/// The rules of all style sheets, looked up by what the last part of their selector names, not
/// tried one by one for every element.
#[derive(Default)]
pub(super) struct Sheet<'a> {
    blocks: Vec<Block>,
    /// In the order they apply.
    rules: Vec<Rule<'a>>,
    by_id: HashMap<&'a str, Vec<u32>>,
    by_class: HashMap<&'a str, Vec<u32>>,
    by_name: HashMap<&'a str, Vec<u32>>,
    others: Vec<u32>,
    /// The `--name: value` that rules and `style` attributes give to elements.
    vars: RefCell<HashMap<NodeId, Vars>>,
}

#[derive(Default)]
struct Vars {
    blocks: Vec<u32>,
    own: HashMap<String, String>,
}

impl<'a> Sheet<'a> {
    pub fn new(texts: impl Iterator<Item = &'a str>) -> Result<Sheet<'a>, Error> {
        let mut sheet = Sheet::default();
        for text in texts {
            let (mut parts, mut lists) = (0, 0);
            for b in text.bytes() {
                parts += u64::from(matches!(b, b' ' | b'>' | b'+' | b'.' | b'#' | b':' | b'['));
                lists += u64::from(matches!(b, b',' | b'{' | b';'));
            }
            // (More than enough: a list of selectors, or a `font:1px a;` each.)
            takes(text.len() as u64 + parts * 64 + lists * 600);
            within()?;
            sheet.read(text);
        }
        sheet.rules.sort_by_cached_key(|rule| rule.selector.weight());
        for (i, rule) in sheet.rules.iter().enumerate() {
            let part = &rule.selector.0[0].0;
            let (mut id, mut class) = (None, None);
            for test in &part.tests {
                match *test {
                    Test::Attribute("id", Compare::Is, name) => id = Some(name),
                    Test::Class(name) => class = Some(name),
                    _ => {}
                }
            }
            let list = match (id, class, part.name) {
                (Some(id), ..) => sheet.by_id.entry(id).or_default(),
                (_, Some(class), _) => sheet.by_class.entry(class).or_default(),
                (.., Some(name)) => sheet.by_name.entry(name).or_default(),
                _ => &mut sheet.others,
            };
            list.push(i as u32);
        }
        Ok(sheet)
    }

    /// At-rules aren't supported and are left out.
    fn read(&mut self, text: &'a str) {
        let mut rest = text;
        loop {
            rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '}' || c == ';');
            if let Some(after) = rest.strip_prefix("<!--").or_else(|| rest.strip_prefix("-->")) {
                rest = after;
                continue;
            }
            if rest.starts_with("/*") {
                rest = &rest[after_comment(rest, 0)..];
                continue;
            }
            if rest.is_empty() {
                return;
            }
            let at_rule = rest.starts_with('@');
            let open = until(rest, 0, |b| b == b'{' || at_rule && b == b';');
            if rest.as_bytes().get(open) != Some(&b'{') {
                rest = rest.get(open + 1..).unwrap_or_default();
                continue;
            }
            let close = until(rest, open + 1, |b| b == b'}');
            if !at_rule {
                self.read_rule(&rest[..open], &rest[open + 1..close]);
            }
            rest = rest.get(close + 1..).unwrap_or_default();
        }
    }

    fn read_rule(&mut self, selectors: &'a str, says: &'a str) {
        let mut block = Block { properties: Vec::new(), vars: vars(says) };
        properties(says, StringStorage::new_owned, |property| block.properties.push(property));
        if block.properties.is_empty() && block.vars.is_empty() {
            return;
        }
        let mut names = Some(selectors);
        while let Some(list) = names {
            let end = until(list, 0, |b| b == b',');
            names = list.get(end + 1..);
            if let Some(selector) = Selector::new(&list[..end]) {
                self.rules.push(Rule { selector, block: self.blocks.len() as u32 });
            }
        }
        self.blocks.push(block);
    }

    /// The rules for an element, in the order they apply.
    fn of(&self, node: Node) -> Result<Vec<&Rule<'a>>, Error> {
        if self.rules.is_empty() {
            return Ok(Vec::new());
        }
        let classes = node.attribute("class").unwrap_or_default();
        let mut found = self.others.clone();
        let mut also = |rules: Option<&Vec<u32>>| {
            if let Some(rules) = rules {
                if spend(rules.len() as u64 / 16) {
                    found.extend(rules);
                }
            }
        };
        also(self.by_name.get(node.tag_name().name()));
        also(node.attribute("id").and_then(|id| self.by_id.get(id)));
        classes.split_ascii_whitespace().for_each(|class| also(self.by_class.get(class)));
        found.sort_unstable();
        found.dedup();
        spend(1 + (found.len() + classes.len()) as u64 / 64);
        let mut rules = Vec::new();
        let mut steps = 0;
        for rule in found.into_iter().map(|i| &self.rules[i as usize]) {
            if rule.selector.at(0, node, &mut steps) == Found::Yes {
                rules.push(rule);
            }
            if steps >= 16 {
                spend(steps / 16);
                steps %= 16;
                within()?;
            }
        }
        within()?;
        Ok(rules)
    }

    /// Calls `push` with what the rules and its `style` attribute say about the element `node`,
    /// which is to be the element `id` in the tree, the weightier later.
    pub fn apply<'input>(
        &self,
        node: Node<'_, 'input>,
        id: NodeId,
        mut push: impl FnMut(Property<'input>),
    ) -> Result<(), Error> {
        let rules = self.of(node)?;
        let style = node.attribute_node("style");
        let blocks: Vec<u32> = rules.iter().map(|r| r.block).filter(|&b| !self.blocks[b as usize].vars.is_empty()).collect();
        let own = style.map(|style| vars(style.value())).unwrap_or_default();
        if !blocks.is_empty() || !own.is_empty() {
            spend(1 + own.len() as u64 / 8);
            self.vars.borrow_mut().insert(id, Vars { blocks, own });
        }
        for rule in rules {
            let block = &self.blocks[rule.block as usize];
            spend(1 + block.properties.len() as u64 / 8);
            within()?;
            block.properties.iter().cloned().for_each(&mut push);
        }
        if let Some(style) = style {
            spend(style.value().len() as u64 / 128);
            within()?;
            match style.value_storage() {
                StringStorage::Borrowed(text) => properties(text, StringStorage::Borrowed, push),
                StringStorage::Owned(text) => properties(text, StringStorage::new_owned, push),
            }
        }
        within()
    }

    /// The value of the attribute `name` of the element `id`, inside of `parent`, as the rest here
    /// can read it. None: nothing here can, and what another rule or attribute says stands, as in
    /// browsers.
    pub fn value<'input>(
        &self,
        name: AId,
        value: StringStorage<'input>,
        id: NodeId,
        parent: NodeId,
        doc: &Document,
    ) -> Option<StringStorage<'input>> {
        if !name.is_presentation() {
            return Some(value);
        }
        if value.contains("var(") {
            let value = self.without_vars(&value, id, parent, doc)?;
            let value = readable(name, &value)?;
            return Some(StringStorage::new_owned(value.as_ref()));
        }
        let is = readable(name, &value)?;
        if is == value.as_str() { Some(value) } else { Some(StringStorage::new_owned(is.as_ref())) }
    }

    /// The value with what its `var(--name, or else)` stand for. None: one stands for nothing.
    fn without_vars(&self, value: &str, id: NodeId, parent: NodeId, doc: &Document) -> Option<String> {
        const MOST: usize = 1 << 16;
        const VAR: &str = "var(";
        let mut value = value.to_string();
        // (A name can stand for itself, or for ten of the next.)
        for _ in 0..64 {
            let Some(at) = value.find(VAR) else { return Some(value) };
            let inside = &value[at + VAR.len()..];
            let end = until(inside, 0, |b| b == b')');
            let (inside, after) = (&inside[..end], inside.get(end + 1..).unwrap_or_default());
            let comma = until(inside, 0, |b| b == b',');
            let is = self.var(trimmed(&inside[..comma]), id, parent, doc);
            let is = is.or_else(|| Some(trimmed(inside.get(comma + 1..)?).to_string()))?;
            if value.len() + is.len() > MOST || !spend(1 + value.len() as u64 / 512) {
                return None;
            }
            value = [&value[..at], &is, after].concat();
        }
        None
    }

    /// What the element `id` or the nearest one around it that says so takes `name` for.
    fn var(&self, name: &str, id: NodeId, parent: NodeId, doc: &Document) -> Option<String> {
        let vars = self.vars.borrow();
        if vars.is_empty() {
            return None;
        }
        let mut climbed = 0;
        let is = std::iter::once(id).chain(doc.get(parent).ancestors().map(|n| n.id)).find_map(|id| {
            climbed += 1;
            let vars = vars.get(&id)?;
            vars.own.get(name).or_else(|| vars.blocks.iter().rev().find_map(|&b| self.blocks[b as usize].vars.get(name)))
        });
        spend(climbed / 16);
        is.cloned()
    }
}

/// `value` if the rest here can read it as the attribute `name`, or else what comes nearest to it.
fn readable(name: AId, value: &str) -> Option<Cow<'_, str>> {
    let paint = matches!(name, AId::Fill | AId::Stroke);
    if paint || matches!(name, AId::StopColor | AId::FloodColor | AId::LightingColor | AId::Color) {
        if matches!(value.len(), 4 | 7) && value.starts_with('#') && value[1..].bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(value.into());
        }
        let mut is = value.trim();
        // (A picture is shown as on a light page.)
        const LIGHT_DARK: &str = "light-dark(";
        while is.get(..LIGHT_DARK.len()).is_some_and(|start| start.eq_ignore_ascii_case(LIGHT_DARK)) {
            is = &is[LIGHT_DARK.len()..];
            is = is[..until(is, 0, |b| b == b',')].trim();
        }
        if let Some((before, _)) = is.split_once("icc-color(") {
            is = before.trim();
        }
        let is = match () {
            _ if is.eq_ignore_ascii_case("rebeccapurple") => "#663399",
            _ if is.eq_ignore_ascii_case("currentcolor") => "currentColor",
            _ if is.eq_ignore_ascii_case("none") && paint => "none",
            _ => is,
        };
        let known = matches!(is, "currentColor" | "inherit")
            || if paint { svgtypes::Paint::from_str(is).is_ok() } else { svgtypes::Color::from_str(is).is_ok() };
        return if known { Some(is.into()) } else { written_out(is).map(Cow::from) };
    }
    let number = matches!(
        name,
        AId::Opacity | AId::FillOpacity | AId::StrokeOpacity | AId::StopOpacity | AId::FloodOpacity | AId::StrokeWidth
    );
    (!number || value == "inherit" || svgtypes::Length::from_str(value).is_ok()).then_some(value.into())
}

/// `rgb(1 2 3 / 50%)`, `oklab(0.7 -0.1 0.1)` and `oklch(70% 0.15 150)` as `#rrggbbaa`: what
/// svgtypes doesn't know, and today's tools write.
fn written_out(color: &str) -> Option<String> {
    let (name, rest) = color.split_once('(')?;
    let numbers = rest.strip_suffix(')')?.replace([',', '/'], " ");
    let mut numbers = numbers.split_ascii_whitespace();
    // Each with what 100% is.
    let mut next = |all: f32| match numbers.next()? {
        "none" => Some(0.0),
        n => match n.strip_suffix('%') {
            Some(n) => Some(n.parse::<f32>().ok()? / 100.0 * all),
            None => n.strip_suffix("deg").unwrap_or(n).parse().ok(),
        },
    };
    let name = name.to_ascii_lowercase();
    let rgb = match name.as_str() {
        "rgb" | "rgba" => [next(255.0)?, next(255.0)?, next(255.0)?],
        "oklab" | "oklch" => {
            let (light, mut a, mut b) = (next(1.0)?, next(0.4)?, next(0.4)?);
            if name == "oklch" {
                let (sin, cos) = b.to_radians().sin_cos();
                (a, b) = (a * cos, a * sin);
            }
            // (Björn Ottosson's numbers, as CSS Color 4 has them. What sRGB can't show is cut off.)
            let l = (light + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
            let m = (light - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
            let s = (light - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
            [
                4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
                -1.268_438 * l + 2.609_757_4 * m - 0.341_319_4 * s,
                -0.004_196_086 * l - 0.703_418_6 * m + 1.707_614_7 * s,
            ]
            .map(|c| 255.0 * if c > 0.003_130_8 { 1.055 * c.powf(1.0 / 2.4) - 0.055 } else { 12.92 * c })
        }
        _ => return None,
    };
    let alpha = next(1.0).unwrap_or(1.0);
    let [r, g, b] = rgb.map(|c| c.round() as u8);
    Some(format!("#{r:02x}{g:02x}{b:02x}{:02x}", (alpha * 255.0).round() as u8))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(text: &str) -> Vec<(&str, &str, bool)> {
        declarations(text).map(|d| (d.name, d.value, d.important)).collect()
    }

    #[test]
    fn declarations_of_a_style() {
        assert_eq!(said("fill:red;stroke : url( \"a;b\" ) ! important ;"), [("fill", "red", false), ("stroke", "url( \"a;b\" )", true)]);
        // Brackets in brackets, as draw.io writes them, and an address with no quotes.
        assert_eq!(
            said("fill: light-dark(rgb(1, 2, 3), var(--x, #121212)); stroke:url(data:a;b'c)"),
            [("fill", "light-dark(rgb(1, 2, 3), var(--x, #121212))", false), ("stroke", "url(data:a;b'c)", false)]
        );
        // One that is wrong doesn't take the others with it.
        assert_eq!(said(";;:x;a;b:;c d:e;fill:red /* ; */;/*;*/x/**/:/**/y"), [("fill", "red", false), ("x", "y", false)]);
        assert_eq!(said("font-family:'a;b\nc;d:e"), [("font-family", "'a;b\nc", false), ("d", "e", false)]);
        for cut in ["a:(", "a:'", "a:\\", "/*", "a:/*", "a:url(", "a:url( ", "\\"] {
            said(cut);
        }
    }

    #[test]
    fn selectors() {
        let text = "<svg><g id='g' class='a b'><g><rect/><path id='p' class='x-1 é' fill='red'/></g></g></svg>";
        let xml = roxmltree::Document::parse(text).unwrap();
        let node = xml.descendants().find(|n| n.has_tag_name("path")).unwrap();
        let is = |s| Selector::new(s).is_some_and(|s| s.at(0, node, &mut 0) == Found::Yes);
        for yes in [
            "*", "path", "path.x-1", ".é", "#p", " g path ", "svg g>path", "#g .x-1", ".a.b g > rect + path", "rect+path",
            "g g path", "[fill]", "[fill=red]", "[fill = 'red']", "[id^=p]", "[class$='é']", "[class*='-1']", "[class~='é']",
            ":root path", "svg:root > g path", "g/**/ path", "g:first-child > g:first-child path", "[class|=x]",
        ] {
            assert!(is(yes), "{yes}");
        }
        for no in [
            "", "svg", "rect", ".x", "svg > path", "g path g", "path rect", "path + rect", "rect ~ path", "path:first-child",
            "path:hover", "path::before", ":root", "[fill=re]", "[id^='']", "> path", "path >", "g > > path", ".", "#", "[", "[]", "a|b",
        ] {
            assert!(!is(no), "{no}");
        }
        let weight = |s| Selector::new(s).unwrap().weight();
        assert!(weight("#a") > weight(".a.b.c g") && weight(".a") > weight("g g g") && weight("*") == 0);
    }

    /// A selector with many parts that all but match took a power of the depth.
    #[test]
    fn selectors_with_many_parts() {
        let text = format!("<svg>{}<g/><rect/>{}</svg>", "<g>".repeat(300), "</g>".repeat(300));
        let xml = roxmltree::Document::parse(&text).unwrap();
        let node = xml.descendants().find(|n| n.has_tag_name("rect")).unwrap();
        for (selector, found) in [
            (format!("x {}rect", "g ".repeat(100)), Found::Nowhere),
            (format!("x {}rect", "g > g g ".repeat(50)), Found::Nowhere),
            (format!("x + {}g + rect", "g > g g ".repeat(50)), Found::Nowhere),
            (format!("{}g + rect", "g > g g ".repeat(50)), Found::Yes),
        ] {
            let mut steps = 0;
            assert_eq!(Selector::new(&selector).unwrap().at(0, node, &mut steps), found, "{selector}");
            assert!(steps < 20_000, "{steps} steps: {selector}");
        }
        assert_eq!(Selector::new(&"g ".repeat(1000)), None);
    }

    #[test]
    fn values_that_can_be_read() {
        for (name, value, is) in [
            (AId::Fill, "#abc", Some("#abc")),
            (AId::Fill, " light-dark( #fff , var(x))", Some("#fff")),
            (AId::Stroke, "Light-Dark(light-dark(rgb(1, 2, 3), red), red)", Some("rgb(1, 2, 3)")),
            (AId::StopColor, "RebeccaPurple", Some("#663399")),
            (AId::Fill, "currentcolor", Some("currentColor")),
            (AId::Fill, "NONE", Some("none")),
            (AId::StopColor, "none", None),
            (AId::Fill, "#cd853f icc-color(a, 0.1)", Some("#cd853f")),
            (AId::Fill, "url(#a) none", Some("url(#a) none")),
            (AId::Fill, "color(display-p3 1 0 0)", None),
            (AId::Fill, "rgb(0 128 255 / 50%)", Some("#0080ff80")),
            (AId::Fill, "RGBA(0, 128, 255, 50%)", Some("#0080ff80")),
            (AId::Fill, "oklch(0.7 0.15 150)", Some("#4cb86aff")),
            (AId::Stroke, "oklch(100% none none / 0.5)", Some("#ffffff80")),
            (AId::StopColor, "oklab(0% 0 0)", Some("#000000ff")),
            (AId::Fill, "oklch(var(--x))", None),
            (AId::Fill, "oklch(0.7 0.15)", None),
            (AId::Fill, "rgb(1 2 3", None),
            (AId::Fill, "color-mix(in srgb, red, blue)", None),
            (AId::Fill, "ffffff", None),
            (AId::Fill, "#é1", None),
            (AId::StrokeWidth, "calc(1px + 1px)", None),
            (AId::Opacity, "50%", Some("50%")),
            (AId::FontFamily, "?", Some("?")),
        ] {
            assert_eq!(readable(name, value).as_deref(), is, "{value}");
        }
    }
}
