// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::iter;
use std::rc::Rc;

use rustc_hash::{FxHashMap, FxHashSet};
use sand::at_rules::counter_style::{
    CounterBound as SandBound, CounterStyle as SandCounterStyle, Symbol as SandSymbol,
    System as SandSystem,
};
use style::counter_style::{CounterBound, CounterStyleRule, Fallback, Negative, Pad, Symbol, System};
use style::properties::LonghandId;
use style::selector_parser::PseudoElement;
use style::values::specified::Integer;
use style::values::CustomIdent;
use style::Atom;
use wave_dom::{Document, NodeId};
use wave_text::bidi_segment::grapheme_boundaries;

use super::{
    format_counter_value, CounterStyleKind, ARMENIAN_TABLE, GEORGIAN_TABLE, GREEK_TABLE,
    ROMAN_TABLE,
};
use crate::sand_style::counter_styles::{CounterStyleRef, SymbolsSystem};

/// Plain bound on the characters one repeated symbol, additive sum or pad may allocate, so a
/// counter value or pad length cannot size an allocation without bound.
const MAX_GENERATED_CHARS: u64 = 120;

/// A name and the tree to look it up from, which is a shadow root or the document. A style that
/// is resolved goes by the tree that has its rule.
pub(crate) type StyleKey = (NodeId, String);

/// The author counter styles in effect for one box build, resolved on first use. Most pages have
/// no rule for one, so formatting does not look any name up there.
pub(crate) struct AuthorCounterStyles<'a> {
    doc: &'a Document,
    has_rules: bool,
    has_shadow_rules: bool,
    resolved: FxHashMap<StyleKey, Rc<ResolvedStyle>>,
}

impl<'a> AuthorCounterStyles<'a> {
    pub(crate) fn new(doc: &'a Document) -> Self {
        let has_shadow_rules = doc.has_shadow_counter_style_rules();
        Self {
            doc,
            has_rules: has_shadow_rules || doc.has_counter_style_rules(),
            has_shadow_rules,
            resolved: FxHashMap::default(),
        }
    }

    /// The tree to look the names up from in the value that `node`, or its `pseudo`, has for
    /// `property`. It costs a walk over rules, which only a page with shadow rules needs.
    pub(crate) fn scope(
        &self,
        node: NodeId,
        pseudo: Option<PseudoElement>,
        property: LonghandId,
    ) -> NodeId {
        if self.has_shadow_rules {
            self.doc.declaring_tree(node, pseudo, property)
        } else {
            self.doc.root()
        }
    }

    /// The style behind `value` if an author made it, by a rule or by `symbols()`. Everything else
    /// is built in, and does not need the parts that rules can set.
    pub(crate) fn find(
        &mut self,
        value: &CounterStyleRef,
        scope: NodeId,
    ) -> Option<Rc<ResolvedStyle>> {
        if let CounterStyleRef::Name(name) = value {
            if !self.has_rules {
                return None;
            }
            self.doc
                .counter_style_tree(&Atom::from(name.as_str()), scope)?;
        }
        Some(self.describe(value, scope))
    }

    fn describe(&mut self, value: &CounterStyleRef, scope: NodeId) -> Rc<ResolvedStyle> {
        match value {
            CounterStyleRef::Name(name) => self.resolve(scope, name),
            CounterStyleRef::Symbols { system, symbols } => {
                Rc::new(ResolvedStyle::anonymous(*system, symbols))
            }
        }
    }

    /// Format `value` as `counter()` does, without the prefix and suffix that only markers
    /// show. A name that no rule or built-in style defines formats as decimal.
    pub(crate) fn format(&mut self, style: &CounterStyleRef, scope: NodeId, value: i32) -> String {
        if let Some(author) = self.find(style, scope) {
            return self.format_author(&author, value);
        }
        let kind = match style {
            CounterStyleRef::Name(name) => CounterStyleKind::from_name(name),
            CounterStyleRef::Symbols { .. } => None,
        };
        format_counter_value(value, kind.unwrap_or(CounterStyleKind::Decimal))
    }

    /// Format a list marker: the affixes stay those of `style` even when the value itself comes
    /// from a fallback style.
    pub(crate) fn format_marker(&mut self, style: &Rc<ResolvedStyle>, value: i32) -> String {
        let text = self.format_author(style, value);
        format!("{}{text}{}", style.prefix, style.suffix)
    }

    fn format_author(&mut self, style: &Rc<ResolvedStyle>, value: i32) -> String {
        let mut tried = FxHashSet::default();
        let mut current = Some(Rc::clone(style));
        while let Some(style) = current {
            if let Some(text) = style.represent(value) {
                return text;
            }
            current = self.fallback_of(&style, &mut tried);
        }
        value.to_string()
    }

    /// The style to try after `style`. `None` means decimal, which formats every value and is also
    /// what a loop of fallbacks ends in.
    fn fallback_of(
        &mut self,
        style: &ResolvedStyle,
        tried: &mut FxHashSet<StyleKey>,
    ) -> Option<Rc<ResolvedStyle>> {
        let (scope, name) = style.fallback.as_ref()?;
        let is_new = tried.insert((*scope, name.clone()));
        is_new.then(|| self.resolve(*scope, name))
    }

    /// Add every character that `format` can return for `style`. Fonts are requested before layout
    /// counts anything, when the value is not known yet.
    pub(crate) fn add_symbols(
        &mut self,
        style: &CounterStyleRef,
        scope: NodeId,
        chars: &mut FxHashSet<char>,
    ) {
        let style = self.describe(style, scope);
        self.add_described_symbols(&style, chars);
    }

    /// Add every character that a marker of `style` can show. As in `format_marker`, the affixes of
    /// a fallback style never do.
    pub(crate) fn add_marker_symbols(
        &mut self,
        style: &CounterStyleRef,
        scope: NodeId,
        chars: &mut FxHashSet<char>,
    ) {
        let style = self.describe(style, scope);
        self.add_described_symbols(&style, chars);
        chars.extend(style.prefix.chars().chain(style.suffix.chars()));
    }

    fn add_described_symbols(&mut self, style: &Rc<ResolvedStyle>, chars: &mut FxHashSet<char>) {
        let mut tried = FxHashSet::default();
        let mut current = Some(Rc::clone(style));
        while let Some(style) = current {
            style.add_symbols(chars);
            if style.formats_every_value() {
                return;
            }
            current = self.fallback_of(&style, &mut tried);
        }
        chars.extend("-0123456789".chars());
    }

    /// The style that `name` means in `scope`: that of an author rule, or a built-in one. The names
    /// in a rule are looked up from the tree of that rule, not from `scope`.
    fn resolve(&mut self, scope: NodeId, name: &str) -> Rc<ResolvedStyle> {
        let doc = self.doc;
        let mut chain: Vec<(StyleKey, CounterStyleRule)> = Vec::new();
        let mut positions = FxHashMap::default();
        let mut next = (scope, name.to_owned());
        let mut style = loop {
            let atom = Atom::from(next.1.as_str());
            let tree = doc.counter_style_tree(&atom, next.0);
            let key = (tree.unwrap_or(doc.root()), next.1);
            if let Some(style) = self.resolved.get(&key) {
                break Rc::clone(style);
            }
            // Every member of an `extends` cycle extends decimal instead of the next member, so
            // none of them may pass its descriptors on to another.
            if let Some(&first) = positions.get(&key) {
                let decimal = Rc::new(ResolvedStyle::predefined(CounterStyleKind::Decimal));
                for (key, rule) in chain.drain(first + 1..) {
                    self.extend(key, &decimal, &rule);
                }
                break decimal;
            }
            let Some(rule) = doc.counter_style_rule(&Atom::from(key.1.as_str()), key.0) else {
                let kind = CounterStyleKind::from_name(&key.1);
                let kind = kind.unwrap_or(CounterStyleKind::Decimal);
                let style = Rc::new(ResolvedStyle::predefined(kind));
                self.resolved.insert(key, Rc::clone(&style));
                break style;
            };
            let base = match rule.resolved_system() {
                System::Extends(base) => Some((key.0, base.0.to_string())),
                _ => None,
            };
            positions.insert(key.clone(), chain.len());
            chain.push((key, rule));
            match base {
                Some(base) => next = base,
                None => break Rc::new(ResolvedStyle::initial()),
            }
        };
        for (key, rule) in chain.into_iter().rev() {
            style = self.extend(key, &style, &rule);
        }
        style
    }

    fn extend(
        &mut self,
        key: StyleKey,
        base: &ResolvedStyle,
        rule: &CounterStyleRule,
    ) -> Rc<ResolvedStyle> {
        let mut style = base.clone();
        style.apply(rule, key.0);
        let style = Rc::new(style);
        self.resolved.insert(key, Rc::clone(&style));
        style
    }
}

#[derive(Clone, Copy, Debug)]
enum Algorithm {
    Cyclic,
    Fixed(i64),
    Symbolic,
    Alphabetic,
    Numeric,
    Additive,
}

/// A counter style with every descriptor filled in, from its own rule, the styles it extends
/// and the initial values. Empty `ranges` mean `auto`, which depends on the algorithm.
#[derive(Clone, Debug)]
pub(crate) struct ResolvedStyle {
    algorithm: Algorithm,
    symbols: Rc<[String]>,
    additive: Rc<[(i64, String)]>,
    negative: (String, String),
    pub(crate) prefix: String,
    pub(crate) suffix: String,
    ranges: Rc<[(i64, i64)]>,
    pad: (usize, String),
    pub(crate) fallback: Option<StyleKey>,
}

impl ResolvedStyle {
    pub(crate) fn initial() -> Self {
        Self {
            algorithm: Algorithm::Symbolic,
            symbols: Rc::new([]),
            additive: Rc::new([]),
            negative: ("-".to_owned(), String::new()),
            prefix: String::new(),
            suffix: ". ".to_owned(),
            ranges: Rc::new([]),
            pad: (0, String::new()),
            fallback: None,
        }
    }

    /// The style that `symbols()` makes. It differs from a rule with the same system and symbols
    /// in its suffix, which is only a space.
    pub(crate) fn anonymous(system: SymbolsSystem, symbols: &[String]) -> Self {
        let algorithm = match system {
            SymbolsSystem::Cyclic => Algorithm::Cyclic,
            SymbolsSystem::Numeric => Algorithm::Numeric,
            SymbolsSystem::Alphabetic => Algorithm::Alphabetic,
            SymbolsSystem::Symbolic => Algorithm::Symbolic,
            SymbolsSystem::Fixed => Algorithm::Fixed(1),
        };
        Self {
            algorithm,
            symbols: Rc::from(symbols),
            suffix: " ".to_owned(),
            ..Self::initial()
        }
    }

    /// A built-in style in the terms of an author rule, so that a rule extending it can
    /// replace any descriptor of it.
    pub(crate) fn predefined(kind: CounterStyleKind) -> Self {
        let initial = Self::initial();
        match kind {
            CounterStyleKind::Decimal | CounterStyleKind::None => Self {
                algorithm: Algorithm::Numeric,
                symbols: ('0'..='9').map(String::from).collect(),
                ..initial
            },
            CounterStyleKind::DecimalLeadingZero => Self {
                pad: (2, "0".to_owned()),
                ..Self::predefined(CounterStyleKind::Decimal)
            },
            CounterStyleKind::LowerAlpha => Self {
                algorithm: Algorithm::Alphabetic,
                symbols: ('a'..='z').map(String::from).collect(),
                ..initial
            },
            CounterStyleKind::UpperAlpha => Self {
                algorithm: Algorithm::Alphabetic,
                symbols: ('A'..='Z').map(String::from).collect(),
                ..initial
            },
            CounterStyleKind::LowerGreek => Self {
                algorithm: Algorithm::Alphabetic,
                symbols: GREEK_TABLE.iter().copied().map(String::from).collect(),
                ..initial
            },
            CounterStyleKind::LowerRoman => {
                Self::predefined_additive(&ROMAN_TABLE, 3999, str::to_ascii_lowercase)
            }
            CounterStyleKind::UpperRoman => {
                Self::predefined_additive(&ROMAN_TABLE, 3999, str::to_owned)
            }
            CounterStyleKind::Armenian => {
                Self::predefined_additive(&ARMENIAN_TABLE, 9999, str::to_owned)
            }
            CounterStyleKind::Georgian => {
                Self::predefined_additive(&GEORGIAN_TABLE, 19_999, str::to_owned)
            }
            CounterStyleKind::Disc
            | CounterStyleKind::Circle
            | CounterStyleKind::Square
            | CounterStyleKind::DisclosureOpen
            | CounterStyleKind::DisclosureClosed => Self {
                algorithm: Algorithm::Cyclic,
                symbols: Rc::new([format_counter_value(1, kind)]),
                suffix: " ".to_owned(),
                ..initial
            },
        }
    }

    fn predefined_additive(
        table: &[(i32, &str)],
        max: i64,
        symbol: impl Fn(&str) -> String,
    ) -> Self {
        let tuple = |&(weight, text): &(i32, &str)| (i64::from(weight), symbol(text));
        Self {
            algorithm: Algorithm::Additive,
            additive: table.iter().map(tuple).collect(),
            ranges: Rc::new([(1, max)]),
            ..Self::initial()
        }
    }

    fn apply(&mut self, rule: &CounterStyleRule, tree: NodeId) {
        self.algorithm = match rule.resolved_system() {
            System::Extends(_) => self.algorithm,
            System::Cyclic => Algorithm::Cyclic,
            System::Fixed { first_symbol_value } => {
                let first = first_symbol_value.as_ref().and_then(Integer::resolve);
                Algorithm::Fixed(first.map_or(1, i64::from))
            }
            System::Symbolic => Algorithm::Symbolic,
            System::Alphabetic => Algorithm::Alphabetic,
            System::Numeric => Algorithm::Numeric,
            System::Additive => Algorithm::Additive,
        };
        let descriptors = rule.descriptors();
        if let Some(symbols) = &descriptors.symbols {
            self.symbols = symbols.0.iter().map(symbol_text).collect();
        }
        if let Some(tuples) = &descriptors.additive_symbols {
            let weight = |integer: &Integer| integer.resolve().map_or(0, |n| i64::from(n).max(0));
            let tuples = tuples.0.iter();
            self.additive = tuples
                .map(|tuple| (weight(&tuple.weight), symbol_text(&tuple.symbol)))
                .collect();
        }
        if let Some(Negative(before, after)) = &descriptors.negative {
            let after = after.as_ref().map(symbol_text);
            self.negative = (symbol_text(before), after.unwrap_or_default());
        }
        if let Some(prefix) = &descriptors.prefix {
            self.prefix = symbol_text(prefix);
        }
        if let Some(suffix) = &descriptors.suffix {
            self.suffix = symbol_text(suffix);
        }
        if let Some(ranges) = &descriptors.range {
            let ranges = ranges.0.iter();
            self.ranges = ranges
                .map(|range| (bound(&range.start, i64::MIN), bound(&range.end, i64::MAX)))
                .collect();
        }
        if let Some(Pad(length, symbol)) = &descriptors.pad {
            let length = length.resolve().and_then(|n| usize::try_from(n).ok());
            self.pad = (length.unwrap_or(0), symbol_text(symbol));
        }
        if let Some(Fallback(CustomIdent(name))) = &descriptors.fallback {
            self.fallback = Some((tree, name.to_string()));
        }
    }

    /// Apply the descriptors of a Sand rule, overriding exactly the ones the rule wrote.
    pub(crate) fn apply_sand(&mut self, rule: &SandCounterStyle, tree: NodeId) {
        if rule.writes("system") {
            self.algorithm = sand_algorithm(&rule.system).unwrap_or(self.algorithm);
        }
        if rule.writes("symbols") {
            self.symbols = rule.symbols.iter().map(sand_symbol_text).collect();
        }
        if rule.writes("additive-symbols") {
            self.additive = rule
                .additive_symbols
                .iter()
                .map(|(weight, symbol)| (i64::from(*weight).max(0), sand_symbol_text(symbol)))
                .collect();
        }
        if rule.writes("negative") {
            let after = rule
                .negative
                .1
                .as_ref()
                .map_or_else(String::new, sand_symbol_text);
            self.negative = (sand_symbol_text(&rule.negative.0), after);
        }
        if rule.writes("prefix") {
            self.prefix = sand_symbol_text(&rule.prefix);
        }
        if rule.writes("suffix") {
            self.suffix = sand_symbol_text(&rule.suffix);
        }
        if rule.writes("range") {
            let ranges = rule.range.iter();
            self.ranges = ranges
                .map(|(start, end)| (sand_bound(start, i64::MIN), sand_bound(end, i64::MAX)))
                .collect();
        }
        if rule.writes("pad") {
            self.pad = (rule.pad.0, sand_symbol_text(&rule.pad.1));
        }
        if let Some(name) = &rule.fallback {
            self.fallback = Some((tree, name.clone()));
        }
    }

    pub(crate) fn add_symbols(&self, chars: &mut FxHashSet<char>) {
        match self.algorithm {
            Algorithm::Additive => {
                chars.extend(self.additive.iter().flat_map(|(_, symbol)| symbol.chars()));
            }
            _ => chars.extend(self.symbols.iter().flat_map(|symbol| symbol.chars())),
        }
        if self.pad.0 > 0 {
            chars.extend(self.pad.1.chars());
        }
        if !self.is_unsigned() {
            chars.extend(self.negative.0.chars().chain(self.negative.1.chars()));
        }
    }

    /// Whether the fallback never formats a value. Past the length cap it still does, but no
    /// real page counts that far.
    pub(crate) fn formats_every_value(&self) -> bool {
        self.ranges.is_empty() && matches!(self.algorithm, Algorithm::Cyclic | Algorithm::Numeric)
    }

    fn is_unsigned(&self) -> bool {
        matches!(self.algorithm, Algorithm::Cyclic | Algorithm::Fixed(_))
    }

    fn in_range(&self, value: i64) -> bool {
        if !self.ranges.is_empty() {
            let mut ranges = self.ranges.iter();
            return ranges.any(|&(start, end)| (start..=end).contains(&value));
        }
        match self.algorithm {
            Algorithm::Cyclic | Algorithm::Fixed(_) | Algorithm::Numeric => true,
            Algorithm::Symbolic | Algorithm::Alphabetic => value >= 1,
            Algorithm::Additive => value >= 0,
        }
    }

    /// The text of `value` without affixes, or `None` when the fallback style must format it.
    /// Both parts of the negative sign count towards the padded length.
    pub(crate) fn represent(&self, value: i32) -> Option<String> {
        let value = i64::from(value);
        if !self.in_range(value) {
            return None;
        }
        let signed = value < 0 && !self.is_unsigned();
        let body = self.generate(if signed { -value } else { value })?;
        let (min_length, pad_symbol) = &self.pad;
        let mut text = String::new();
        if *min_length > 0 {
            let mut length = graphemes(&body);
            if signed {
                length += graphemes(&self.negative.0) + graphemes(&self.negative.1);
            }
            let missing = min_length.saturating_sub(length) as u64;
            text = concat(iter::once((pad_symbol.as_str(), missing)))?;
        }
        text.push_str(&body);
        if signed {
            text.insert_str(0, &self.negative.0);
            text.push_str(&self.negative.1);
        }
        Some(text)
    }

    fn generate(&self, value: i64) -> Option<String> {
        let count = self.symbols.len() as i64;
        match self.algorithm {
            Algorithm::Cyclic => {
                let index = (value - 1).checked_rem_euclid(count)?;
                self.symbols.get(index as usize).cloned()
            }
            Algorithm::Fixed(first) => {
                let index = usize::try_from(value - first).ok()?;
                self.symbols.get(index).cloned()
            }
            Algorithm::Symbolic => {
                let index = u64::try_from(value - 1).ok()?;
                let repeats = index.checked_div(count as u64)? + 1;
                let symbol = self.symbols.get((index % count as u64) as usize)?;
                concat(iter::once((symbol.as_str(), repeats)))
            }
            Algorithm::Alphabetic if value < 1 => None,
            Algorithm::Alphabetic => self.positional(value, 1),
            Algorithm::Numeric => self.positional(value, 0),
            Algorithm::Additive => self.sum(value),
        }
    }

    /// Digits of `value` in base `symbols.len()`. `lowest` is the value of the first symbol:
    /// zero for numeric styles, one for alphabetic styles, which have no zero digit.
    fn positional(&self, value: i64, lowest: i64) -> Option<String> {
        let base = self.symbols.len() as i64;
        if base < 2 {
            return None;
        }
        let mut digits = Vec::with_capacity(8);
        let mut rest = value;
        loop {
            rest -= lowest;
            digits.push(self.symbols.get((rest % base) as usize)?);
            rest /= base;
            if rest == 0 {
                break;
            }
        }
        concat(digits.into_iter().rev().map(|digit| (digit.as_str(), 1)))
    }

    fn sum(&self, value: i64) -> Option<String> {
        if value == 0 {
            let zero = self.additive.iter().find(|(weight, _)| *weight == 0)?;
            return Some(zero.1.clone());
        }
        let mut rest = value;
        let mut parts = Vec::new();
        for (weight, symbol) in self.additive.iter() {
            if (1..=rest).contains(weight) {
                parts.push((symbol.as_str(), (rest / weight) as u64));
                rest %= weight;
            }
        }
        if rest != 0 {
            return None;
        }
        concat(parts.into_iter())
    }
}

/// Repeat each symbol its number of times, or give `None` past the plain allocation bound.
/// The bound is checked before each symbol is repeated, so an oversized count allocates nothing.
fn concat<'a>(parts: impl Iterator<Item = (&'a str, u64)>) -> Option<String> {
    let mut out = String::new();
    let mut total = 0u64;
    for (symbol, count) in parts {
        let chars = symbol.chars().count() as u64;
        total = total.saturating_add(chars.saturating_mul(count));
        if total > MAX_GENERATED_CHARS {
            return None;
        }
        if chars > 0 {
            out.extend(iter::repeat_n(symbol, count as usize));
        }
    }
    Some(out)
}

fn graphemes(text: &str) -> usize {
    grapheme_boundaries(text).len().saturating_sub(1)
}

fn symbol_text(symbol: &Symbol) -> String {
    match symbol {
        Symbol::String(text) => text.to_string(),
        Symbol::Ident(ident) => ident.0.to_string(),
    }
}

fn bound(bound: &CounterBound, infinite: i64) -> i64 {
    match bound {
        CounterBound::Integer(value) => value.resolve().map_or(infinite, i64::from),
        CounterBound::Infinite => infinite,
    }
}

fn sand_algorithm(system: &SandSystem) -> Option<Algorithm> {
    match system {
        SandSystem::Cyclic => Some(Algorithm::Cyclic),
        SandSystem::Fixed(first) => Some(Algorithm::Fixed(i64::from(*first))),
        SandSystem::Symbolic => Some(Algorithm::Symbolic),
        SandSystem::Alphabetic => Some(Algorithm::Alphabetic),
        SandSystem::Numeric => Some(Algorithm::Numeric),
        SandSystem::Additive => Some(Algorithm::Additive),
        SandSystem::Extends(_) => None,
    }
}

fn sand_symbol_text(symbol: &SandSymbol) -> String {
    match symbol {
        SandSymbol::Ident(name) => name.clone(),
        SandSymbol::String(text) => text.clone(),
    }
}

fn sand_bound(bound: &SandBound, infinite: i64) -> i64 {
    match bound {
        SandBound::Integer(value) => i64::from(*value),
        SandBound::Infinite => infinite,
    }
}

#[cfg(test)]
mod tests;
