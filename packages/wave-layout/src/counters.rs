// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Lists and Counters Level 3 scoping, formatting, and list markers.

use std::rc::Rc;

use wave_dom::NodeId;

pub(crate) use author::{AuthorCounterStyles, ResolvedStyle};

/// Longest generated string that one counter expression may make.
pub(crate) const MAX_GENERATED_CHARS: usize = 4096;

mod author;
#[cfg(test)]
mod shadow_tests;

/// A single counter operation applied to an element in tree order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CounterOp {
    /// Create a counter in the current scope, replacing a same-depth counter.
    Reset {
        name: String,
        value: i32,
        reversed: bool,
    },
    /// Set an existing in-scope counter, or instantiate it at zero and set it.
    Set { name: String, value: i32 },
    /// Increment an existing in-scope counter, or instantiate it at zero.
    Increment { name: String, delta: i32 },
}

impl CounterOp {
    pub(crate) fn name(&self) -> &str {
        match self {
            Self::Reset { name, .. } | Self::Set { name, .. } | Self::Increment { name, .. } => {
                name
            }
        }
    }
}

/// Built-in counter style used to format a counter value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CounterStyleKind {
    Decimal,
    DecimalLeadingZero,
    LowerRoman,
    UpperRoman,
    LowerAlpha,
    UpperAlpha,
    LowerGreek,
    Armenian,
    Georgian,
    Disc,
    Circle,
    Square,
    DisclosureOpen,
    DisclosureClosed,
    None,
}

/// Predefined counter style names and the style each resolves to.
const STYLE_NAMES: [(&str, CounterStyleKind); 17] = [
    ("decimal", CounterStyleKind::Decimal),
    ("decimal-leading-zero", CounterStyleKind::DecimalLeadingZero),
    ("lower-roman", CounterStyleKind::LowerRoman),
    ("upper-roman", CounterStyleKind::UpperRoman),
    ("lower-alpha", CounterStyleKind::LowerAlpha),
    ("lower-latin", CounterStyleKind::LowerAlpha),
    ("upper-alpha", CounterStyleKind::UpperAlpha),
    ("upper-latin", CounterStyleKind::UpperAlpha),
    ("lower-greek", CounterStyleKind::LowerGreek),
    ("armenian", CounterStyleKind::Armenian),
    ("georgian", CounterStyleKind::Georgian),
    ("disc", CounterStyleKind::Disc),
    ("circle", CounterStyleKind::Circle),
    ("square", CounterStyleKind::Square),
    ("disclosure-open", CounterStyleKind::DisclosureOpen),
    ("disclosure-closed", CounterStyleKind::DisclosureClosed),
    ("none", CounterStyleKind::None),
];

impl CounterStyleKind {
    /// Resolve a predefined CSS counter style name.
    pub fn from_name(name: &str) -> Option<Self> {
        let name = name.trim();
        STYLE_NAMES
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, kind)| *kind)
    }
}

/// Resolved `list-style-type` used to render a default marker.
#[derive(Clone, Debug)]
pub(crate) enum MarkerStyle {
    None,
    BuiltIn(CounterStyleKind),
    Author(Rc<ResolvedStyle>),
    Text(String),
}

impl MarkerStyle {
    /// Resolve a `list-style-type` name that no author rule defines. As in `counter()`, a name
    /// without a built-in style counts in decimal.
    pub fn from_name(name: &str) -> Self {
        Self::BuiltIn(CounterStyleKind::from_name(name).unwrap_or(CounterStyleKind::Decimal))
    }
}

/// Render the default marker text for `style` and `ordinal`. `author` has the styles that an
/// author's style falls back to.
pub(crate) fn format_marker(
    style: &MarkerStyle,
    ordinal: i32,
    author: &mut AuthorCounterStyles<'_>,
) -> Option<String> {
    let text = match style {
        MarkerStyle::None | MarkerStyle::BuiltIn(CounterStyleKind::None) => return None,
        MarkerStyle::Author(style) => return Some(author.format_marker(style, ordinal)),
        MarkerStyle::Text(text) => return Some(text.clone()),
        MarkerStyle::BuiltIn(CounterStyleKind::Disc) => "\u{2022} ",
        MarkerStyle::BuiltIn(CounterStyleKind::Circle) => "\u{25E6} ",
        MarkerStyle::BuiltIn(CounterStyleKind::Square) => "\u{25AA} ",
        MarkerStyle::BuiltIn(CounterStyleKind::DisclosureOpen) => "\u{25BE} ",
        MarkerStyle::BuiltIn(CounterStyleKind::DisclosureClosed) => "\u{25B8} ",
        MarkerStyle::BuiltIn(CounterStyleKind::Decimal) => return Some(format!("{ordinal}. ")),
        MarkerStyle::BuiltIn(kind) => {
            let mut out = format_counter_value(ordinal, *kind);
            out.push_str(". ");
            return Some(out);
        }
    };
    Some(text.to_owned())
}

#[derive(Clone, Debug)]
struct ActiveCounter {
    name: Box<str>,
    value: i32,
    depth: u32,
    reversed: bool,
    /// Whether it is the innermost one of that name wherever these elements are on the page. An
    /// element around them can have one that takes its place, or that it goes on from.
    is_own: bool,
}

#[derive(Clone, Copy, Debug)]
struct Frame {
    node: Option<NodeId>,
    depth: u32,
    child_depth: u32,
}

/// Single-pass tree-order counter evaluator with nested counter scopes.
#[derive(Clone, Debug, Default)]
pub struct CounterResolver {
    counters: Vec<ActiveCounter>,
    frames: Vec<Frame>,
}

impl CounterResolver {
    /// Create an empty resolver.
    pub fn new() -> Self {
        Self {
            counters: Vec::new(),
            frames: Vec::with_capacity(32),
        }
    }

    /// Enter an element and apply its counter operations at its tree depth.
    pub fn enter_element(
        &mut self,
        node: NodeId,
        ops: &[CounterOp],
        is_list_item: bool,
        is_contents: bool,
    ) {
        let depth = self.frames.last().map_or(0, |frame| frame.child_depth);
        let child_depth = if is_contents { depth } else { depth + 1 };
        self.frames.push(Frame {
            node: Some(node),
            depth,
            child_depth,
        });
        if ops.is_empty() && !is_list_item {
            return;
        }
        for op in ops {
            if matches!(op, CounterOp::Reset { .. }) {
                self.apply_op(op, depth);
            }
        }
        let mut increments_list_item = false;
        for op in ops {
            if let CounterOp::Increment { name, .. } = op {
                increments_list_item |= name == "list-item";
                self.apply_op(op, depth);
            }
        }
        if is_list_item && !increments_list_item {
            let delta = if self.counter("list-item").is_some_and(|c| c.reversed) {
                -1
            } else {
                1
            };
            self.increment_counter("list-item", delta, depth);
        }
        for op in ops {
            if matches!(op, CounterOp::Set { .. }) {
                self.apply_op(op, depth);
            }
        }
    }

    /// Enter a pseudo-element scope and apply its counter operations.
    pub fn enter_pseudo(&mut self, ops: &[CounterOp]) {
        let depth = self.frames.last().map_or(0, |frame| frame.child_depth);
        self.frames.push(Frame {
            node: None,
            depth,
            child_depth: depth,
        });
        for op in ops {
            self.apply_op(op, depth);
        }
    }

    /// Exit a pseudo-element.
    pub fn exit_pseudo(&mut self) {
        if let Some(frame) = self.frames.pop() {
            self.close_scopes(frame.depth);
        }
    }

    /// Exit an element.
    pub fn exit_element(&mut self, node: NodeId) {
        let Some(position) = self
            .frames
            .iter()
            .rposition(|frame| frame.node == Some(node))
        else {
            return;
        };
        let depth = self.frames[position].depth;
        self.frames.truncate(position);
        self.close_scopes(depth);
    }

    /// Close the scopes of an element or pseudo-element at `depth`. Descendant scopes go, and its
    /// own scope goes when an outer counter of the same name is still in scope, so following
    /// siblings continue that one.
    fn close_scopes(&mut self, depth: u32) {
        if self.counters.is_empty() {
            return;
        }
        // Counters are pushed in tree order, so the shallower ones are a prefix.
        let outer_end = self
            .counters
            .partition_point(|counter| counter.depth < depth);
        let mut write = outer_end;
        for read in outer_end..self.counters.len() {
            let drop_entry = self.counters[read].depth > depth
                || self.counters[..outer_end]
                    .iter()
                    .any(|o| o.name == self.counters[read].name);
            if drop_entry {
                continue;
            }
            if write != read {
                self.counters.swap(write, read);
            }
            self.counters[write].is_own = false;
            write += 1;
        }
        self.counters.truncate(write);
    }

    /// Return the innermost value of `name`, or zero when no counter is in scope.
    pub fn value(&self, name: &str) -> i32 {
        self.counter(name).map_or(0, |counter| counter.value)
    }

    /// Whether the value of `name` would be the same if the elements so far were anywhere else on
    /// the page.
    pub(crate) fn is_own(&self, name: &str) -> bool {
        self.counter(name).is_some_and(|counter| counter.is_own)
    }

    /// Format all values of `name` with `format`, joined by `sep`. A counter that is not in
    /// scope formats as a single zero.
    pub fn format_counters(
        &self,
        name: &str,
        sep: &str,
        mut format: impl FnMut(i32) -> String,
    ) -> String {
        let mut out = String::new();
        let mut seen = false;
        for counter in self
            .counters
            .iter()
            .filter(|counter| &*counter.name == name)
        {
            if seen && !push_capped(&mut out, sep) {
                return out;
            }
            let full = push_capped(&mut out, &format(counter.value));
            seen = true;
            if !full {
                return out;
            }
        }
        if seen {
            out
        } else {
            let mut out = String::new();
            push_capped(&mut out, &format(0));
            out
        }
    }

    /// Remove all counters and frames while retaining allocations.
    pub fn clear(&mut self) {
        self.counters.clear();
        self.frames.clear();
    }

    fn apply_op(&mut self, op: &CounterOp, depth: u32) {
        match op {
            CounterOp::Reset {
                name,
                value,
                reversed,
            } => self.reset_counter(name, *value, *reversed, depth),
            CounterOp::Set { name, value } => self.set_counter(name, *value, depth),
            CounterOp::Increment { name, delta } => self.increment_counter(name, *delta, depth),
        }
    }

    fn counter(&self, name: &str) -> Option<&ActiveCounter> {
        self.counters
            .iter()
            .rev()
            .find(|counter| &*counter.name == name)
    }

    fn reset_counter(&mut self, name: &str, value: i32, reversed: bool, depth: u32) {
        let replaced = self
            .counters
            .iter()
            .rposition(|counter| &*counter.name == name && counter.depth == depth);
        if let Some(index) = replaced {
            self.counters.remove(index);
        }
        self.counters.push(ActiveCounter {
            name: Box::from(name),
            value,
            depth,
            reversed,
            is_own: true,
        });
    }

    fn set_counter(&mut self, name: &str, value: i32, depth: u32) {
        if let Some(counter) = self.counter_mut(name) {
            counter.value = value;
            return;
        }
        self.push_counter(name, value, depth);
    }

    fn increment_counter(&mut self, name: &str, delta: i32, depth: u32) {
        if let Some(counter) = self.counter_mut(name) {
            if let Some(value) = counter.value.checked_add(delta) {
                counter.value = value;
            }
            return;
        }
        self.push_counter(name, delta, depth);
    }

    fn counter_mut(&mut self, name: &str) -> Option<&mut ActiveCounter> {
        self.counters
            .iter_mut()
            .rev()
            .find(|counter| &*counter.name == name)
    }

    fn push_counter(&mut self, name: &str, value: i32, depth: u32) {
        self.counters.push(ActiveCounter {
            name: Box::from(name),
            value,
            depth,
            reversed: false,
            is_own: false,
        });
    }
}

/// Format `value` using a built-in CSS counter style.
/// Append `text` up to the generated string limit, keeping UTF-8 boundaries.
fn push_capped(out: &mut String, text: &str) -> bool {
    let room = MAX_GENERATED_CHARS.saturating_sub(out.len());
    if room == 0 {
        return false;
    }
    if text.len() <= room {
        out.push_str(text);
        return out.len() < MAX_GENERATED_CHARS;
    }
    let mut end = room;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    out.push_str(&text[..end]);
    false
}

pub fn format_counter_value(value: i32, style: CounterStyleKind) -> String {
    match style {
        CounterStyleKind::Decimal => value.to_string(),
        // The minus sign counts towards the two characters, so -7 needs no zero.
        CounterStyleKind::DecimalLeadingZero => format!("{value:02}"),
        CounterStyleKind::LowerRoman => roman(value, false),
        CounterStyleKind::UpperRoman => roman(value, true),
        CounterStyleKind::LowerAlpha => alpha(value, b'a'),
        CounterStyleKind::UpperAlpha => alpha(value, b'A'),
        CounterStyleKind::LowerGreek => greek_lower(value),
        CounterStyleKind::Armenian => {
            additive(value, 9999, &ARMENIAN_TABLE).unwrap_or_else(|| value.to_string())
        }
        CounterStyleKind::Georgian => {
            additive(value, 19_999, &GEORGIAN_TABLE).unwrap_or_else(|| value.to_string())
        }
        CounterStyleKind::Disc => "\u{2022}".to_owned(),
        CounterStyleKind::Circle => "\u{25E6}".to_owned(),
        CounterStyleKind::Square => "\u{25AA}".to_owned(),
        CounterStyleKind::DisclosureOpen => "\u{25BE}".to_owned(),
        CounterStyleKind::DisclosureClosed => "\u{25B8}".to_owned(),
        CounterStyleKind::None => String::new(),
    }
}

const ARMENIAN_TABLE: [(i32, &str); 36] = [
    (9000, "Ք"),
    (8000, "Փ"),
    (7000, "Ւ"),
    (6000, "Ց"),
    (5000, "Ր"),
    (4000, "Տ"),
    (3000, "Վ"),
    (2000, "Ս"),
    (1000, "Ռ"),
    (900, "Ջ"),
    (800, "Պ"),
    (700, "Չ"),
    (600, "Ո"),
    (500, "Շ"),
    (400, "Ն"),
    (300, "Յ"),
    (200, "Մ"),
    (100, "Ճ"),
    (90, "Ղ"),
    (80, "Ձ"),
    (70, "Հ"),
    (60, "Կ"),
    (50, "Ծ"),
    (40, "Խ"),
    (30, "Լ"),
    (20, "Ի"),
    (10, "Ժ"),
    (9, "Թ"),
    (8, "Ը"),
    (7, "Է"),
    (6, "Զ"),
    (5, "Ե"),
    (4, "Դ"),
    (3, "Գ"),
    (2, "Բ"),
    (1, "Ա"),
];

const GEORGIAN_TABLE: [(i32, &str); 37] = [
    (10_000, "ჵ"),
    (9000, "ჰ"),
    (8000, "ჯ"),
    (7000, "ჴ"),
    (6000, "ხ"),
    (5000, "ჭ"),
    (4000, "წ"),
    (3000, "ძ"),
    (2000, "ც"),
    (1000, "ჩ"),
    (900, "შ"),
    (800, "ყ"),
    (700, "ღ"),
    (600, "ქ"),
    (500, "ფ"),
    (400, "ჳ"),
    (300, "ტ"),
    (200, "ს"),
    (100, "რ"),
    (90, "ჟ"),
    (80, "პ"),
    (70, "ო"),
    (60, "ჲ"),
    (50, "ნ"),
    (40, "მ"),
    (30, "ლ"),
    (20, "კ"),
    (10, "ი"),
    (9, "თ"),
    (8, "ჱ"),
    (7, "ზ"),
    (6, "ვ"),
    (5, "ე"),
    (4, "დ"),
    (3, "გ"),
    (2, "ბ"),
    (1, "ა"),
];

const GREEK_TABLE: [char; 24] = [
    'α', 'β', 'γ', 'δ', 'ε', 'ζ', 'η', 'θ', 'ι', 'κ', 'λ', 'μ', 'ν', 'ξ', 'ο', 'π', 'ρ', 'σ', 'τ',
    'υ', 'φ', 'χ', 'ψ', 'ω',
];

fn additive(value: i32, max: i32, table: &[(i32, &str)]) -> Option<String> {
    if !(1..=max).contains(&value) {
        return None;
    }
    let mut remaining = value;
    let mut out = String::with_capacity(8);
    for &(amount, symbol) in table {
        while remaining >= amount {
            out.push_str(symbol);
            remaining -= amount;
        }
    }
    Some(out)
}

fn bijective(value: i32, base: u32, digit: impl Fn(u32) -> char) -> String {
    if value <= 0 {
        return value.to_string();
    }
    let mut remaining = value as u32;
    let mut digits = Vec::with_capacity(8);
    while remaining > 0 {
        remaining -= 1;
        digits.push(digit(remaining % base));
        remaining /= base;
    }
    digits.into_iter().rev().collect()
}

fn greek_lower(value: i32) -> String {
    bijective(value, 24, |index| GREEK_TABLE[index as usize])
}

const ROMAN_TABLE: [(i32, &str); 13] = [
    (1000, "M"),
    (900, "CM"),
    (500, "D"),
    (400, "CD"),
    (100, "C"),
    (90, "XC"),
    (50, "L"),
    (40, "XL"),
    (10, "X"),
    (9, "IX"),
    (5, "V"),
    (4, "IV"),
    (1, "I"),
];

fn roman(value: i32, uppercase: bool) -> String {
    if !(1..=3999).contains(&value) {
        return value.to_string();
    }
    let mut remaining = value;
    let mut out = String::with_capacity(16);
    for &(amount, symbol) in &ROMAN_TABLE {
        while remaining >= amount {
            for ch in symbol.chars() {
                let ch = if uppercase {
                    ch
                } else {
                    ch.to_ascii_lowercase()
                };
                out.push(ch);
            }
            remaining -= amount;
        }
    }
    out
}

fn alpha(value: i32, base: u8) -> String {
    bijective(value, 26, |index| char::from(base + index as u8))
}

#[cfg(test)]
mod tests {
    use super::CounterStyleKind as Style;
    use super::{format_counter_value, AuthorCounterStyles, MarkerStyle};
    use wave_dom::Document;

    #[test]
    fn predefined_styles_and_ranges() {
        assert_eq!(format_counter_value(1, Style::Armenian), "Ա");
        assert_eq!(format_counter_value(11, Style::Armenian), "ԺԱ");
        assert_eq!(format_counter_value(10_000, Style::Armenian), "10000");
        assert_eq!(format_counter_value(2, Style::Georgian), "ბ");
        assert_eq!(format_counter_value(10, Style::Georgian), "ი");
        assert_eq!(format_counter_value(400, Style::Georgian), "ჳ");
        assert_eq!(format_counter_value(10_000, Style::Georgian), "ჵ");
        assert_eq!(format_counter_value(19_999, Style::Georgian), "ჵჰშჟთ");
        assert_eq!(format_counter_value(20_000, Style::Georgian), "20000");
        assert_eq!(format_counter_value(24, Style::LowerGreek), "ω");
        assert_eq!(format_counter_value(25, Style::LowerGreek), "αα");
        assert_eq!(format_counter_value(0, Style::LowerGreek), "0");
    }

    #[test]
    fn generated_counter_text_is_capped() {
        let mut resolver = super::CounterResolver::new();
        for value in 0..1000 {
            resolver.counters.push(super::ActiveCounter {
                name: Box::from("c"),
                value,
                depth: value as u32,
                reversed: false,
                is_own: true,
            });
        }
        let out = resolver.format_counters("c", "é|", |value| value.to_string());
        assert!(out.len() <= super::MAX_GENERATED_CHARS);
        assert!(out.is_char_boundary(out.len()));
        let short = super::CounterResolver::new();
        assert_eq!(
            short.format_counters("c", "|", |value| value.to_string()),
            "0"
        );
        let mut two = super::CounterResolver::new();
        for (depth, value) in [(0, 1), (1, 2)] {
            two.counters.push(super::ActiveCounter {
                name: Box::from("c"),
                value,
                depth,
                reversed: false,
                is_own: true,
            });
        }
        assert_eq!(
            two.format_counters("c", "|", |value| value.to_string()),
            "1|2"
        );
    }

    #[test]
    fn undefined_names_mark_items_in_decimal() {
        let style = MarkerStyle::from_name("not-a-counter-style");
        let doc = Document::new();
        let text = super::format_marker(&style, 5, &mut AuthorCounterStyles::new(&doc));
        assert_eq!(text.as_deref(), Some("5. "));
    }
}
