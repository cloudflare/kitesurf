// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Lists and Counters Level 3 scoping, formatting, and list markers.

use std::rc::Rc;

use wave_dom::NodeId;

pub(crate) use author::{AuthorCounterStyles, ResolvedStyle};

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
    match style {
        MarkerStyle::None => None,
        MarkerStyle::Author(style) => Some(author.format_marker(style, ordinal)),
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

#[derive(Clone, Debug)]
struct ActiveCounter {
    name: String,
    value: i32,
    depth: usize,
    reversed: bool,
    /// Whether it is the innermost one of that name wherever these elements are on the page. An
    /// element around them can have one that takes its place, or that it goes on from.
    is_own: bool,
    /// A counter instantiated by a pseudo-element scope, which ends with that pseudo-element.
    pseudo_owned: bool,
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
                self.apply_op(op, depth, false);
            }
        }
        let mut increments_list_item = false;
        for op in ops {
            if let CounterOp::Increment { name, .. } = op {
                increments_list_item |= name == "list-item";
                self.apply_op(op, depth, false);
            }
        }
        if is_list_item && !increments_list_item {
            let delta = match self.counter("list-item") {
                Some(counter) if counter.reversed => -1,
                _ => 1,
            };
            self.increment_counter("list-item", delta, depth, false);
        }
        for op in ops {
            if matches!(op, CounterOp::Set { .. }) {
                self.apply_op(op, depth, false);
            }
        }
    }

    /// Enter a pseudo-element scope and apply its counter operations.
    pub fn enter_pseudo(&mut self, ops: &[CounterOp], is_list_item: bool) {
        let depth = self.frames.last().map_or(0, |frame| frame.child_depth);
        self.frames.push(Frame {
            node: None,
            depth,
            child_depth: depth,
        });
        for op in ops {
            if matches!(op, CounterOp::Reset { .. }) {
                self.apply_op(op, depth, true);
            }
        }
        let mut increments_list_item = false;
        for op in ops {
            if let CounterOp::Increment { name, .. } = op {
                increments_list_item |= name == "list-item";
                self.apply_op(op, depth, true);
            }
        }
        if is_list_item && !increments_list_item {
            let delta = match self.counter("list-item") {
                Some(counter) if counter.reversed => -1,
                _ => 1,
            };
            self.increment_counter("list-item", delta, depth, true);
        }
        for op in ops {
            if matches!(op, CounterOp::Set { .. }) {
                self.apply_op(op, depth, true);
            }
        }
    }

    /// Exit a pseudo-element, dropping the counters it instantiated.
    pub fn exit_pseudo(&mut self) {
        if let Some(frame) = self.frames.pop() {
            self.counters
                .retain(|counter| !counter.pseudo_owned && counter.depth <= frame.depth);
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

    /// Close descendant scopes at `depth`. Counters instantiated at `depth` stay for following
    /// siblings and their descendants until the parent exits.
    fn close_scopes(&mut self, depth: usize) {
        self.counters.retain(|counter| counter.depth <= depth);
        for counter in &mut self.counters {
            counter.is_own &= counter.depth < depth;
        }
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

    /// Return the values of `name` from outermost to innermost scope.
    pub fn values(&self, name: &str) -> Vec<i32> {
        self.counters
            .iter()
            .filter(|counter| counter.name == name)
            .map(|counter| counter.value)
            .collect()
    }

    /// Format all values of `name` with `format`, joined by `sep`. A counter that is not in
    /// scope formats as a single zero.
    pub fn format_counters(
        &self,
        name: &str,
        sep: &str,
        mut format: impl FnMut(i32) -> String,
    ) -> String {
        let values = self.values(name);
        if values.is_empty() {
            return format(0);
        }
        let mut out = String::new();
        for (index, value) in values.into_iter().enumerate() {
            if index > 0 {
                out.push_str(sep);
            }
            out.push_str(&format(value));
        }
        out
    }

    /// Remove all counters and frames while retaining allocations.
    pub fn clear(&mut self) {
        self.counters.clear();
        self.frames.clear();
    }

    fn apply_op(&mut self, op: &CounterOp, depth: usize, pseudo_owned: bool) {
        match op {
            CounterOp::Reset {
                name,
                value,
                reversed,
            } => self.reset_counter(name, *value, *reversed, depth, pseudo_owned),
            CounterOp::Set { name, value } => self.set_counter(name, *value, depth, pseudo_owned),
            CounterOp::Increment { name, delta } => {
                self.increment_counter(name, *delta, depth, pseudo_owned)
            }
        }
    }

    fn counter(&self, name: &str) -> Option<&ActiveCounter> {
        self.counters
            .iter()
            .rev()
            .find(|counter| counter.name == name)
    }

    fn reset_counter(
        &mut self,
        name: &str,
        value: i32,
        reversed: bool,
        depth: usize,
        pseudo_owned: bool,
    ) {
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
            is_own: true,
            pseudo_owned,
        });
    }

    fn set_counter(&mut self, name: &str, value: i32, depth: usize, pseudo_owned: bool) {
        if let Some(counter) = self.counter_mut(name) {
            counter.value = value;
            return;
        }
        self.push_counter(name, value, depth, pseudo_owned);
    }

    fn increment_counter(&mut self, name: &str, delta: i32, depth: usize, pseudo_owned: bool) {
        if let Some(counter) = self.counter_mut(name) {
            if let Some(value) = counter.value.checked_add(delta) {
                counter.value = value;
            }
            return;
        }
        self.push_counter(name, delta, depth, pseudo_owned);
    }

    fn counter_mut(&mut self, name: &str) -> Option<&mut ActiveCounter> {
        self.counters
            .iter_mut()
            .rev()
            .find(|counter| counter.name == name)
    }

    fn push_counter(&mut self, name: &str, value: i32, depth: usize, pseudo_owned: bool) {
        self.counters.push(ActiveCounter {
            name: name.to_owned(),
            value,
            depth,
            reversed: false,
            is_own: false,
            pseudo_owned,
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

// The minus sign counts towards the two characters, so -7 needs no zero.
fn decimal_leading_zero(value: i32) -> String {
    format!("{value:02}")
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
    use super::{format_counter_value, AuthorCounterStyles, CounterOp, CounterResolver, MarkerStyle};
    use wave_dom::{Document, NodeId};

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
    fn undefined_names_mark_items_in_decimal() {
        let style = MarkerStyle::from_name("not-a-counter-style");
        let doc = Document::new();
        let text = super::format_marker(&style, 5, &mut AuthorCounterStyles::new(&doc));
        assert_eq!(text.as_deref(), Some("5. "));
    }

    fn node(index: u32) -> NodeId {
        NodeId::from_index(index).expect("valid node index")
    }

    fn reset(name: &str, value: i32, reversed: bool) -> CounterOp {
        CounterOp::Reset {
            name: name.to_owned(),
            value,
            reversed,
        }
    }

    fn increment(name: &str, delta: i32) -> CounterOp {
        CounterOp::Increment {
            name: name.to_owned(),
            delta,
        }
    }

    fn set(name: &str, value: i32) -> CounterOp {
        CounterOp::Set {
            name: name.to_owned(),
            value,
        }
    }

    #[test]
    fn counters_at_an_elements_depth_live_for_following_siblings() {
        let mut resolver = CounterResolver::new();
        resolver.enter_element(node(0), &[reset("c", 1, false)], false, false);
        resolver.enter_element(node(1), &[reset("c", 5, false)], false, false);
        resolver.exit_element(node(1));
        assert_eq!(resolver.value("c"), 5);
        resolver.enter_element(node(2), &[increment("c", 1)], false, false);
        assert_eq!(resolver.value("c"), 6);
        resolver.exit_element(node(2));
        resolver.exit_element(node(0));
        assert_eq!(resolver.value("c"), 1);
    }

    #[test]
    fn pseudo_counters_end_with_the_pseudo_element() {
        let mut resolver = CounterResolver::new();
        resolver.enter_element(node(0), &[reset("c", 1, false)], false, false);
        resolver.enter_pseudo(&[reset("c", 9, false), reset("d", 4, false)], false);
        assert_eq!(resolver.value("c"), 9);
        assert_eq!(resolver.value("d"), 4);
        resolver.exit_pseudo();
        assert_eq!(resolver.value("c"), 1);
        assert_eq!(resolver.value("d"), 0);
        resolver.enter_pseudo(&[increment("c", 1)], false);
        resolver.exit_pseudo();
        assert_eq!(resolver.value("c"), 2);
        resolver.enter_pseudo(&[], true);
        assert_eq!(resolver.value("list-item"), 1);
        resolver.exit_pseudo();
        assert_eq!(resolver.value("list-item"), 0);
    }

    #[test]
    fn counter_ops_apply_reset_then_increment_then_set() {
        let mut resolver = CounterResolver::new();
        resolver.enter_element(
            node(0),
            &[set("c", 10), increment("c", 2), reset("c", 1, false)],
            false,
            false,
        );
        assert_eq!(resolver.value("c"), 10);
    }

    #[test]
    fn list_item_items_increment_unless_an_explicit_increment_names_them() {
        let mut resolver = CounterResolver::new();
        resolver.enter_element(node(0), &[reset("list-item", 5, false)], true, false);
        assert_eq!(resolver.value("list-item"), 6);
        resolver.exit_element(node(0));
        let mut resolver = CounterResolver::new();
        resolver.enter_element(
            node(0),
            &[reset("list-item", 5, false), increment("list-item", 3)],
            true,
            false,
        );
        assert_eq!(resolver.value("list-item"), 8);
        let mut resolver = CounterResolver::new();
        resolver.enter_element(node(0), &[reset("list-item", 5, true)], true, false);
        assert_eq!(resolver.value("list-item"), 4);
    }
}
