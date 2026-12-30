// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Counter style references and author counter styles resolved from Sand rules.

use std::rc::Rc;

use rustc_hash::{FxHashMap, FxHashSet};
use sand::at_rules::counter_style::{CounterStyle as SandStyle, System};
use sand::limits::StyleLimits;
use sand::syntax::{tokenize, unescape_css, TokenKind};
use wave_dom::NodeId;

use super::text_font::unquote_css_string;
use crate::counters::{format_counter_value, CounterStyleKind, ResolvedStyle};

/// A name held as text, in place of a Stylo `Atom`.
pub type IdentName = String;

/// The style of a `counter()` or `counters()` function: a name, or `symbols()`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CounterStyleRef {
    Name(String),
    Symbols {
        system: SymbolsSystem,
        symbols: Box<[String]>,
    },
}

/// The system keyword of a `symbols()` counter style.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SymbolsSystem {
    Cyclic,
    Numeric,
    Alphabetic,
    Symbolic,
    Fixed,
}

impl SymbolsSystem {
    fn from_keyword(word: &str) -> Option<Self> {
        let systems = [
            ("cyclic", Self::Cyclic),
            ("numeric", Self::Numeric),
            ("alphabetic", Self::Alphabetic),
            ("symbolic", Self::Symbolic),
            ("fixed", Self::Fixed),
        ];
        let (_, system) = systems
            .iter()
            .find(|(name, _)| word.eq_ignore_ascii_case(name))?;
        Some(*system)
    }
}

/// Parse the serialized counter style of a `counter()` or `counters()` function.
pub(crate) fn parse_counter_style_ref(style: &str) -> CounterStyleRef {
    let inner = style
        .get(..8)
        .filter(|prefix| prefix.eq_ignore_ascii_case("symbols("))
        .and_then(|_| style.strip_suffix(')'))
        .map(|rest| &rest[8..]);
    let Some(inner) = inner else {
        return CounterStyleRef::Name(style.to_owned());
    };
    let tokens = tokenize(inner, &StyleLimits::default());
    let mut system = SymbolsSystem::Symbolic;
    let mut symbols = Vec::new();
    let mut first = true;
    for token in &tokens {
        let text = token.span.slice(inner);
        match token.kind {
            TokenKind::Whitespace | TokenKind::Eof => continue,
            TokenKind::Ident => {
                let word = unescape_css(text);
                let keyword = if first {
                    SymbolsSystem::from_keyword(&word)
                } else {
                    None
                };
                if let Some(found) = keyword {
                    system = found;
                } else {
                    symbols.push(word.into_owned());
                }
            }
            TokenKind::String => symbols.push(unquote_css_string(text)),
            _ => {}
        }
        first = false;
    }
    CounterStyleRef::Symbols {
        system,
        symbols: symbols.into_boxed_slice(),
    }
}

/// Finds the author rule for a name as seen from a tree, with the tree that defines it. Rules that
/// are not valid are skipped, as the cascade skips them.
pub type RuleLookup<'a> = &'a mut dyn FnMut(&str, NodeId) -> Option<(NodeId, SandStyle)>;

type StyleKey = (NodeId, String);

/// The author counter styles of one box build, resolved from Sand rules on first use.
pub(crate) struct SandAuthorCounterStyles<'a> {
    root: NodeId,
    lookup: RuleLookup<'a>,
    resolved: FxHashMap<StyleKey, Rc<ResolvedStyle>>,
}

impl<'a> SandAuthorCounterStyles<'a> {
    pub(crate) fn new(root: NodeId, lookup: RuleLookup<'a>) -> Self {
        Self {
            root,
            lookup,
            resolved: FxHashMap::default(),
        }
    }

    /// The style behind `value` if an author rule or `symbols()` made it.
    pub(crate) fn find(
        &mut self,
        value: &CounterStyleRef,
        scope: NodeId,
    ) -> Option<Rc<ResolvedStyle>> {
        match value {
            CounterStyleRef::Name(name) => {
                if (self.lookup)(name, scope).is_none() {
                    return None;
                }
                Some(self.resolve(scope, name))
            }
            CounterStyleRef::Symbols { system, symbols } => {
                Some(Rc::new(ResolvedStyle::anonymous(*system, symbols)))
            }
        }
    }

    /// Format `value` as `counter()` does, without the affixes that only markers show.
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

    /// Format a list marker, keeping the affixes of `style` even through a fallback.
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

    fn fallback_of(
        &mut self,
        style: &ResolvedStyle,
        tried: &mut FxHashSet<StyleKey>,
    ) -> Option<Rc<ResolvedStyle>> {
        let (scope, name) = style.fallback.as_ref()?;
        let is_new = tried.insert((*scope, name.clone()));
        is_new.then(|| self.resolve(*scope, name))
    }

    fn describe(&mut self, value: &CounterStyleRef, scope: NodeId) -> Rc<ResolvedStyle> {
        match value {
            CounterStyleRef::Name(name) => self.resolve(scope, name),
            CounterStyleRef::Symbols { system, symbols } => {
                Rc::new(ResolvedStyle::anonymous(*system, symbols))
            }
        }
    }

    /// Add every character that `format` can return for `style`.
    pub(crate) fn add_symbols(
        &mut self,
        style: &CounterStyleRef,
        scope: NodeId,
        chars: &mut FxHashSet<char>,
    ) {
        let style = self.describe(style, scope);
        self.add_described_symbols(&style, chars);
    }

    /// Add every character that a marker of `style` can show. The affixes of a fallback style
    /// never do.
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

    /// The style that `name` means in `scope`: that of an author rule, or a built-in one. The
    /// names in a rule are looked up from the tree of that rule, not from `scope`.
    fn resolve(&mut self, scope: NodeId, name: &str) -> Rc<ResolvedStyle> {
        let mut chain: Vec<(StyleKey, SandStyle)> = Vec::new();
        let mut positions = FxHashMap::default();
        let mut next = (scope, name.to_owned());
        let mut style = loop {
            let found = (self.lookup)(&next.1, next.0);
            let key = match &found {
                Some((tree, _)) => (*tree, next.1.clone()),
                None => (self.root, next.1.clone()),
            };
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
            let Some((tree, rule)) = found else {
                let kind = CounterStyleKind::from_name(&key.1);
                let kind = kind.unwrap_or(CounterStyleKind::Decimal);
                let style = Rc::new(ResolvedStyle::predefined(kind));
                self.resolved.insert(key, Rc::clone(&style));
                break style;
            };
            let base = match &rule.system {
                System::Extends(base) => Some((tree, base.clone())),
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
        rule: &SandStyle,
    ) -> Rc<ResolvedStyle> {
        let mut style = base.clone();
        style.apply_sand(rule, key.0);
        let style = Rc::new(style);
        self.resolved.insert(key, Rc::clone(&style));
        style
    }
}

#[cfg(test)]
mod tests;
