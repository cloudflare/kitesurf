// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Lists and Counters Level 3 counter scoping and formatting.

use crate::NodeId;

/// A single counter operation applied to an element in tree order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CounterOp {
    /// Create a counter in the current scope, replacing a same-scope sibling counter.
    /// `reversed` makes list items decrement this counter instead of incrementing it.
    Reset {
        name: String,
        value: i32,
        reversed: bool,
    },
    /// Set an existing in-scope counter, or instantiate it at zero and set it.
    Set { name: String, value: i32 },
    /// Increment an existing in-scope counter, or instantiate it at zero and increment it.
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
    Disc,
    Circle,
    Square,
    None,
}

/// Counter operations and list metadata for one element.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CounterNodeOps {
    pub node: NodeId,
    pub ops: Vec<CounterOp>,
    pub is_list_item: bool,
    pub reversed_list_count: Option<i32>,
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
    node: NodeId,
    depth: usize,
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
        reversed_list_count: Option<i32>,
    ) {
        let depth = self.frames.len();
        self.frames.push(Frame { node, depth });

        if let Some(count) = reversed_list_count {
            self.reset_counter("list-item", count.saturating_add(1), true, depth);
        }
        self.apply_ops_ordered(ops, is_list_item, depth);
    }

    /// Exit an element. Descendant scopes go; counters created at this depth stay in scope for
    /// following siblings until their parent exits.
    pub fn exit_element(&mut self, node: NodeId) {
        let Some(position) = self.frames.iter().rposition(|frame| frame.node == node) else {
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

    fn apply_ops_ordered(&mut self, ops: &[CounterOp], is_list_item: bool, depth: usize) {
        // CSS Lists resolves counters in reset, increment, then set order. The automatic
        // list-item increment joins counter-increment unless list-item is incremented explicitly.
        for op in ops {
            if let CounterOp::Reset { .. } = op {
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
            if let CounterOp::Set { .. } = op {
                self.apply_op(op, depth);
            }
        }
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
            counter.value = counter.value.saturating_add(delta);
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
        CounterStyleKind::Disc => "\u{2022}".to_owned(),
        CounterStyleKind::Circle => "\u{25E6}".to_owned(),
        CounterStyleKind::Square => "\u{25AA}".to_owned(),
        CounterStyleKind::None => String::new(),
    }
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
    use super::{format_counter_value, CounterOp, CounterResolver};
    use crate::NodeId;

    fn node(index: u32) -> NodeId {
        NodeId::from_index(index).expect("valid node index")
    }

    fn reset(name: &str, value: i32) -> CounterOp {
        CounterOp::Reset {
            name: name.to_owned(),
            value,
            reversed: false,
        }
    }

    fn set(name: &str, value: i32) -> CounterOp {
        CounterOp::Set {
            name: name.to_owned(),
            value,
        }
    }

    fn inc(name: &str, delta: i32) -> CounterOp {
        CounterOp::Increment {
            name: name.to_owned(),
            delta,
        }
    }

    fn enter(resolver: &mut CounterResolver, index: u32, ops: &[CounterOp]) {
        resolver.enter_element(node(index), ops, false, None);
    }

    fn exit(resolver: &mut CounterResolver, index: u32) {
        resolver.exit_element(node(index));
    }

    fn sections(resolver: &CounterResolver) -> String {
        resolver.format_counters("section", ".", Style::Decimal)
    }

    fn assert_cases(style: Style, cases: &[(i32, &str)]) {
        for &(value, expected) in cases {
            assert_eq!(format_counter_value(value, style), expected);
        }
    }

    #[test]
    fn nested_resets_increments_and_sibling_replacement() {
        let mut r = CounterResolver::new();
        enter(&mut r, 0, &[reset("c", 0)]);
        enter(&mut r, 1, &[reset("c", 5), inc("c", 2)]);
        assert_eq!(r.value("c"), 7);
        assert_eq!(r.values("c"), vec![0, 7]);
        enter(&mut r, 2, &[reset("c", 0), inc("c", 3)]);
        assert_eq!(r.value("c"), 3);
        assert_eq!(r.values("c"), vec![0, 7, 3]);
        exit(&mut r, 2);
        assert_eq!(r.values("c"), vec![0, 7, 3]);
        exit(&mut r, 1);
        assert_eq!(r.values("c"), vec![0, 7]);
        enter(&mut r, 3, &[reset("c", 9)]);
        assert_eq!(r.values("c"), vec![0, 9]);
        enter(&mut r, 4, &[inc("c", 1)]);
        assert_eq!(r.values("c"), vec![0, 10]);
    }

    #[test]
    fn reset_counter_is_inherited_by_following_siblings() {
        let mut r = CounterResolver::new();
        enter(&mut r, 0, &[reset("c", 0)]);
        for index in 1..=3 {
            enter(&mut r, index, &[inc("c", 1)]);
            assert_eq!(r.value("c"), index as i32);
            exit(&mut r, index);
        }
        enter(&mut r, 4, &[reset("c", 98)]);
        assert_eq!(r.values("c"), vec![3, 98]);
        exit(&mut r, 4);
        enter(&mut r, 5, &[inc("c", 1)]);
        assert_eq!(r.value("c"), 99);
        assert_eq!(r.values("c"), vec![3, 99]);
        exit(&mut r, 5);
        exit(&mut r, 0);
        assert_eq!(r.values("c"), vec![3]);
    }

    #[test]
    fn reset_without_an_outer_counter_lives_for_following_siblings() {
        let mut r = CounterResolver::new();
        enter(&mut r, 0, &[]);
        enter(&mut r, 1, &[reset("c", 5)]);
        exit(&mut r, 1);
        enter(&mut r, 2, &[]);
        assert_eq!(r.value("c"), 5);
        assert_eq!(r.values("c"), vec![5]);
    }

    #[test]
    fn nested_reset_is_seen_by_following_siblings() {
        let mut r = CounterResolver::new();
        enter(&mut r, 0, &[reset("list-item", 0)]);
        enter(&mut r, 1, &[inc("list-item", 1)]);
        enter(&mut r, 2, &[reset("list-item", 0)]);
        enter(&mut r, 3, &[inc("list-item", 1)]);
        assert_eq!(r.format_counters("list-item", ".", Style::Decimal), "1.1");
        exit(&mut r, 3);
        exit(&mut r, 2);
        enter(&mut r, 4, &[inc("list-item", 1)]);
        assert_eq!(r.format_counters("list-item", ".", Style::Decimal), "1.2");
    }

    #[test]
    fn increment_instantiates_a_sibling_scoped_counter() {
        let mut r = CounterResolver::new();
        enter(&mut r, 0, &[]);
        enter(&mut r, 1, &[inc("n", 1)]);
        assert_eq!(r.value("n"), 1);
        exit(&mut r, 1);
        enter(&mut r, 2, &[inc("n", 1)]);
        assert_eq!(r.value("n"), 2);
        exit(&mut r, 2);
        exit(&mut r, 0);
        enter(&mut r, 3, &[inc("n", 1)]);
        assert_eq!(r.value("n"), 1);
        exit(&mut r, 3);
    }

    #[test]
    fn counter_ops_apply_in_reset_increment_set_order() {
        let mut r = CounterResolver::new();
        enter(&mut r, 0, &[set("n", 7)]);
        assert_eq!(r.value("n"), 7);
        exit(&mut r, 0);
        enter(&mut r, 1, &[set("n", 6), inc("n", 2)]);
        assert_eq!(r.value("n"), 6);
        exit(&mut r, 1);
        enter(&mut r, 2, &[set("n", 0), inc("n", 2)]);
        assert_eq!(r.value("n"), 0);
        exit(&mut r, 2);
        enter(&mut r, 3, &[inc("n", 2), reset("n", 5)]);
        assert_eq!(r.value("n"), 7);
        exit(&mut r, 3);
    }

    #[test]
    fn list_item_automatic_increment_runs_between_increment_and_set() {
        let mut r = CounterResolver::new();
        enter(&mut r, 0, &[reset("list-item", 0)]);
        r.enter_element(node(1), &[set("list-item", 0)], true, None);
        assert_eq!(r.value("list-item"), 0);
        r.exit_element(node(1));
        r.enter_element(node(2), &[reset("list-item", 5)], true, None);
        assert_eq!(r.value("list-item"), 6);
        r.exit_element(node(2));
        r.enter_element(node(3), &[inc("list-item", 3)], true, None);
        assert_eq!(r.value("list-item"), 9);
        r.exit_element(node(3));
        r.enter_element(node(4), &[inc("list-item", 0)], true, None);
        assert_eq!(r.value("list-item"), 9);
        r.exit_element(node(4));
    }

    #[test]
    fn counters_join_nested_sections() {
        let mut r = CounterResolver::new();
        enter(&mut r, 0, &[reset("section", 0)]);
        enter(&mut r, 1, &[inc("section", 1)]);
        assert_eq!(sections(&r), "1");
        enter(&mut r, 2, &[reset("section", 0)]);
        enter(&mut r, 3, &[inc("section", 1)]);
        assert_eq!(sections(&r), "1.1");
        exit(&mut r, 3);
        enter(&mut r, 4, &[inc("section", 1)]);
        assert_eq!(sections(&r), "1.2");
        exit(&mut r, 4);
        exit(&mut r, 2);
        exit(&mut r, 1);
        enter(&mut r, 5, &[inc("section", 1)]);
        assert_eq!(sections(&r), "2");
        enter(&mut r, 6, &[reset("section", 0)]);
        enter(&mut r, 7, &[inc("section", 1)]);
        assert_eq!(sections(&r), "2.1");
    }

    #[test]
    fn ordered_lists_count_down_when_reversed_and_up_otherwise() {
        let mut r = CounterResolver::new();
        r.enter_element(node(0), &[], false, Some(3));
        for (index, expected) in ["3", "2", "1"].into_iter().enumerate() {
            let item = node(index as u32 + 1);
            r.enter_element(item, &[], true, None);
            assert_eq!(r.format_counter("list-item", Style::Decimal), expected);
            r.exit_element(item);
        }

        let mut r = CounterResolver::new();
        enter(&mut r, 0, &[reset("list-item", 0)]);
        for expected in 1..=3 {
            let item = node(expected as u32);
            r.enter_element(item, &[], true, None);
            assert_eq!(r.value("list-item"), expected);
            r.exit_element(item);
        }
    }

    #[test]
    fn counter_set_existing_and_missing() {
        let mut r = CounterResolver::new();
        enter(&mut r, 0, &[reset("c", 5)]);
        enter(&mut r, 1, &[set("c", 9)]);
        assert_eq!(r.value("c"), 9);
        assert_eq!(r.values("c"), vec![9]);
        exit(&mut r, 1);
        enter(&mut r, 2, &[set("missing", 7)]);
        assert_eq!(r.value("missing"), 7);
        assert_eq!(r.values("missing"), vec![7]);
        exit(&mut r, 2);
        enter(&mut r, 3, &[inc("missing", 2)]);
        assert_eq!(r.value("missing"), 9);
        assert_eq!(r.value("never"), 0);
        assert_eq!(r.format_counter("never", Style::Decimal), "0");
    }

    #[test]
    fn clear_drops_all_state() {
        let mut r = CounterResolver::new();
        enter(&mut r, 0, &[reset("c", 4)]);
        assert_eq!(r.value("c"), 4);
        r.clear();
        assert_eq!(r.value("c"), 0);
        assert!(r.values("c").is_empty());
    }

    #[test]
    fn roman_numerals() {
        let upper = Style::UpperRoman;
        assert_cases(upper, &[(1, "I"), (4, "IV"), (9, "IX")]);
        assert_cases(upper, &[(42, "XLII"), (1999, "MCMXCIX")]);
        assert_cases(upper, &[(3999, "MMMCMXCIX"), (0, "0"), (4000, "4000")]);
        assert_eq!(format_counter_value(42, Style::LowerRoman), "xlii");
        assert_eq!(format_counter_value(1999, Style::LowerRoman), "mcmxcix");
        assert_eq!(format_counter_value(-3, Style::UpperRoman), "-3");
    }

    #[test]
    fn bijective_alpha() {
        let lower = Style::LowerAlpha;
        assert_cases(lower, &[(1, "a"), (26, "z"), (27, "aa"), (28, "ab")]);
        assert_cases(lower, &[(0, "0"), (-1, "-1")]);
        let upper = Style::UpperAlpha;
        assert_cases(upper, &[(1, "A"), (26, "Z"), (27, "AA"), (28, "AB")]);
        assert_cases(upper, &[(0, "0")]);
    }

    #[test]
    fn decimal_leading_zero_and_symbols() {
        let style = Style::DecimalLeadingZero;
        assert_cases(style, &[(-5, "-5"), (0, "00"), (7, "07"), (12, "12")]);
        assert_cases(Style::Decimal, &[(-3, "-3"), (42, "42")]);
        assert_eq!(format_counter_value(1, Style::Disc), "\u{2022}");
        assert_eq!(format_counter_value(1, Style::Circle), "\u{25E6}");
        assert_eq!(format_counter_value(1, Style::Square), "\u{25AA}");
        assert_eq!(format_counter_value(1, Style::None), "");
    }
}
