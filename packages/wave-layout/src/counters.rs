// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Lists and Counters Level 3 scoping, formatting, and list markers.

use rustc_hash::FxHashMap;
use wave_dom::{Document, NodeId};

const MAX_ALIAS_CHAIN: usize = 8;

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

impl CounterStyleKind {
    /// Resolve a predefined CSS counter style name.
    pub fn from_name(name: &str) -> Option<Self> {
        let lower = name.trim().to_ascii_lowercase();
        Some(match lower.as_str() {
            "decimal" => Self::Decimal,
            "decimal-leading-zero" => Self::DecimalLeadingZero,
            "lower-roman" => Self::LowerRoman,
            "upper-roman" => Self::UpperRoman,
            "lower-alpha" | "lower-latin" => Self::LowerAlpha,
            "upper-alpha" | "upper-latin" => Self::UpperAlpha,
            "lower-greek" => Self::LowerGreek,
            "armenian" => Self::Armenian,
            "georgian" => Self::Georgian,
            "disc" => Self::Disc,
            "circle" => Self::Circle,
            "square" => Self::Square,
            "disclosure-open" => Self::DisclosureOpen,
            "disclosure-closed" => Self::DisclosureClosed,
            "none" => Self::None,
            _ => return None,
        })
    }
}

/// Resolved `list-style-type` used to render a default marker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkerStyle {
    None,
    BuiltIn(CounterStyleKind),
    Text(String),
    Unknown,
}

impl MarkerStyle {
    /// Resolve a named `list-style-type`, keeping unknown names distinct.
    pub fn from_name(name: &str) -> Self {
        match CounterStyleKind::from_name(name) {
            Some(kind) => Self::BuiltIn(kind),
            None => Self::Unknown,
        }
    }
}

/// Render the default marker text for `style` and `ordinal`.
pub fn format_marker(style: &MarkerStyle, ordinal: i32) -> Option<String> {
    match style {
        MarkerStyle::None => None,
        MarkerStyle::Unknown => Some("\u{25A1}".to_owned()),
        MarkerStyle::Text(text) => Some(text.clone()),
        MarkerStyle::BuiltIn(CounterStyleKind::None) => None,
        MarkerStyle::BuiltIn(CounterStyleKind::Disc) => Some("\u{2022} ".to_owned()),
        MarkerStyle::BuiltIn(CounterStyleKind::Circle) => Some("\u{25E6} ".to_owned()),
        MarkerStyle::BuiltIn(CounterStyleKind::Square) => Some("\u{25AA} ".to_owned()),
        MarkerStyle::BuiltIn(CounterStyleKind::DisclosureOpen) => Some("\u{25BE} ".to_owned()),
        MarkerStyle::BuiltIn(CounterStyleKind::DisclosureClosed) => Some("\u{25B8} ".to_owned()),
        MarkerStyle::BuiltIn(kind) => Some(format!("{}. ", format_counter_value(ordinal, *kind))),
    }
}

/// Author `@counter-style` rules whose only descriptor is `system: extends`, folded from the
/// per-sheet aliases wave-dom keeps because Stylo's Servo build drops the at-rule.
#[derive(Clone, Debug, Default)]
pub(crate) struct CounterStyleAliases {
    bases: FxHashMap<String, String>,
}

impl CounterStyleAliases {
    /// Fold the document's alias rules in cascade order, so a later rule or tombstone replaces
    /// an earlier rule of the same name.
    pub(crate) fn from_document(doc: &Document) -> Self {
        let mut aliases = Self::default();
        doc.for_each_counter_style_alias(|name, base| aliases.set(name, base));
        aliases
    }

    fn set(&mut self, name: &str, base: Option<&str>) {
        if let Some(base) = base {
            self.bases.insert(name.to_owned(), style_name_key(base));
        } else {
            self.bases.remove(name);
        }
    }

    /// The built-in style `name` extends through at most `MAX_ALIAS_CHAIN` aliases; `None` when
    /// the chain is longer, cycles, or ends at a style Wave does not implement.
    pub(crate) fn resolve(&self, name: &str) -> Option<CounterStyleKind> {
        let mut base = self.bases.get(name)?;
        for _ in 0..MAX_ALIAS_CHAIN {
            let Some(next) = self.bases.get(base) else {
                let kind = CounterStyleKind::from_name(base)?;
                return (kind != CounterStyleKind::None).then_some(kind);
            };
            base = next;
        }
        None
    }
}

/// Lowercase a predefined `extends` target as Stylo lowercases predefined names, so a target
/// written in any case meets the rule names and `list-style-type` values Stylo produced.
fn style_name_key(name: &str) -> String {
    match CounterStyleKind::from_name(name) {
        Some(_) => name.to_ascii_lowercase(),
        None => name.to_owned(),
    }
}

#[derive(Clone, Debug)]
struct ActiveCounter {
    name: String,
    value: i32,
    depth: usize,
    reversed: bool,
}

#[derive(Clone, Copy, Debug)]
struct Frame {
    node: Option<NodeId>,
    depth: usize,
    child_depth: usize,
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
        Self::default()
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
            let delta = match self.counter("list-item") {
                Some(counter) if counter.reversed => -1,
                _ => 1,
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

    /// Exit a pseudo-element, keeping its counters visible to following siblings.
    pub fn exit_pseudo(&mut self) {
        let Some(frame) = self.frames.pop() else {
            return;
        };
        self.counters.retain(|counter| counter.depth <= frame.depth);
    }

    /// Exit an element, dropping descendant scopes while keeping its own scopes.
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
        self.counters.retain(|counter| counter.depth <= depth);
    }

    /// Return the innermost value of `name`, or zero when no counter is in scope.
    pub fn value(&self, name: &str) -> i32 {
        self.counter(name).map_or(0, |counter| counter.value)
    }

    /// Return the values of `name` from outermost to innermost scope.
    pub fn values(&self, name: &str) -> Vec<i32> {
        self.counters
            .iter()
            .filter(|counter| counter.name == name)
            .map(|counter| counter.value)
            .collect()
    }

    /// Format the innermost value of `name` with `style`.
    pub fn format_counter(&self, name: &str, style: CounterStyleKind) -> String {
        format_counter_value(self.value(name), style)
    }

    /// Format all values of `name` with `style`, joined by `sep`.
    pub fn format_counters(&self, name: &str, sep: &str, style: CounterStyleKind) -> String {
        let values = self.values(name);
        if values.is_empty() {
            return format_counter_value(0, style);
        }
        let mut out = String::new();
        for (index, value) in values.into_iter().enumerate() {
            if index > 0 {
                out.push_str(sep);
            }
            out.push_str(&format_counter_value(value, style));
        }
        out
    }

    /// Remove all counters and frames while retaining allocations.
    pub fn clear(&mut self) {
        self.counters.clear();
        self.frames.clear();
    }

    fn apply_op(&mut self, op: &CounterOp, depth: usize) {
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
            .find(|counter| counter.name == name)
    }

    fn reset_counter(&mut self, name: &str, value: i32, reversed: bool, depth: usize) {
        let replaced = self
            .counters
            .iter()
            .rposition(|counter| counter.name == name && counter.depth == depth);
        if let Some(index) = replaced {
            self.counters.remove(index);
        }
        self.counters.push(ActiveCounter {
            name: name.to_owned(),
            value,
            depth,
            reversed,
        });
    }

    fn set_counter(&mut self, name: &str, value: i32, depth: usize) {
        if let Some(counter) = self.counter_mut(name) {
            counter.value = value;
            return;
        }
        self.push_counter(name, value, depth);
    }

    fn increment_counter(&mut self, name: &str, delta: i32, depth: usize) {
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
            .find(|counter| counter.name == name)
    }

    fn push_counter(&mut self, name: &str, value: i32, depth: usize) {
        self.counters.push(ActiveCounter {
            name: name.to_owned(),
            value,
            depth,
            reversed: false,
        });
    }
}

/// Format `value` using a built-in CSS counter style.
pub fn format_counter_value(value: i32, style: CounterStyleKind) -> String {
    match style {
        CounterStyleKind::Decimal => value.to_string(),
        CounterStyleKind::DecimalLeadingZero => decimal_leading_zero(value),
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

fn greek_lower(value: i32) -> String {
    if value <= 0 {
        return value.to_string();
    }
    let mut remaining = value as u32;
    let mut digits = Vec::with_capacity(8);
    while remaining > 0 {
        remaining -= 1;
        let index = (remaining % 24) as usize;
        digits.push(GREEK_TABLE[index]);
        remaining /= 24;
    }
    digits.reverse();
    digits.into_iter().collect()
}

fn decimal_leading_zero(value: i32) -> String {
    match value {
        0 => "00".to_owned(),
        1..=9 => format!("0{value}"),
        -9..=-1 => format!("-0{}", value.unsigned_abs()),
        _ => value.to_string(),
    }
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
    if value <= 0 {
        return value.to_string();
    }
    let mut remaining = value as u32;
    let mut digits = Vec::with_capacity(8);
    while remaining > 0 {
        remaining -= 1;
        digits.push(base + (remaining % 26) as u8);
        remaining /= 26;
    }
    digits.reverse();
    let mut out = String::with_capacity(digits.len());
    for digit in digits {
        out.push(char::from(digit));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::CounterStyleKind as Style;
    use super::{format_counter_value, CounterStyleAliases, MarkerStyle};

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
    fn marker_fallback_for_unknown_name() {
        let style = MarkerStyle::from_name("not-a-counter-style");
        assert_eq!(super::format_marker(&style, 1).as_deref(), Some("□"));
    }

    #[test]
    fn extends_aliases_resolve_through_bounded_chains() {
        let mut aliases = CounterStyleAliases::default();
        aliases.set("my-circle", Some("Circle"));
        aliases.set("outer", Some("my-circle"));
        aliases.set("lower-roman", Some("Upper-Roman"));
        aliases.set("loop-a", Some("loop-b"));
        aliases.set("loop-b", Some("loop-a"));
        aliases.set("unimplemented", Some("hebrew"));
        aliases.set("dropped", Some("disc"));
        aliases.set("dropped", None);
        assert_eq!(aliases.resolve("my-circle"), Some(Style::Circle));
        assert_eq!(aliases.resolve("outer"), Some(Style::Circle));
        assert_eq!(aliases.resolve("lower-roman"), Some(Style::UpperRoman));
        for name in ["loop-a", "unimplemented", "dropped", "undefined"] {
            assert_eq!(aliases.resolve(name), None, "{name}");
        }
    }
}
