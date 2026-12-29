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

    /// Add every character that `format` can return for `style`.
    pub(crate) fn add_symbols(
        &mut self,
        style: &CounterStyleRef,
        scope: NodeId,
        chars: &mut FxHashSet<char>,
    ) {
        if let Some(style) = self.find(style, scope) {
            self.add_described_symbols(&style, chars);
        }
    }

    /// Add every character that a marker of `style` can show. The affixes of a fallback style
    /// never do.
    pub(crate) fn add_marker_symbols(
        &mut self,
        style: &CounterStyleRef,
        scope: NodeId,
        chars: &mut FxHashSet<char>,
    ) {
        if let Some(style) = self.find(style, scope) {
            self.add_described_symbols(&style, chars);
            chars.extend(style.prefix.chars().chain(style.suffix.chars()));
        }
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
mod tests {
    use super::*;
    use crate::counters::AuthorCounterStyles;
    use sand::at_rules::counter_style::parse;
    use wave_dom::Document;

    const RULES: &[(&str, &str)] = &[
        ("cyc", "system: cyclic; symbols: a b c;"),
        ("fix", "system: fixed; symbols: a b;"),
        ("fix5", "system: fixed 5; symbols: a b;"),
        ("sym", "symbols: '*' '+';"),
        ("alpha", "system: alphabetic; symbols: x y;"),
        ("num", "system: numeric; symbols: o i;"),
        ("add", "system: additive; additive-symbols: 6 vi, 5 v, 1 i;"),
        ("zero", "system: additive; additive-symbols: 5 v, 0 nil;"),
        (
            "neg",
            "system: numeric; symbols: '0' '1'; negative: '(' ')';",
        ),
        ("wide", "system: extends lower-roman; range: auto;"),
        (
            "below",
            "system: additive; additive-symbols: 5 v, calc(-1) nil;",
        ),
        (
            "affix",
            "system: cyclic; symbols: x; suffix: '! '; pad: 2 '0';",
        ),
        ("keep", "system: extends affix; suffix: '. '; pad: 0 '';"),
        ("pad", "system: extends decimal; pad: 4 '0';"),
        (
            "both",
            "system: extends pad; pad: 5 '0'; negative: '(' ')';",
        ),
        ("mark", "system: extends decimal; pad: 3 'e\u{301}';"),
        (
            "few",
            "system: cyclic; symbols: x; range: 1 2, 5 infinite; fallback: lower-roman;",
        ),
        ("loop-a", "system: fixed; symbols: a; fallback: loop-b;"),
        ("loop-b", "system: fixed 2; symbols: b; fallback: loop-a;"),
        ("lost", "system: fixed; symbols: a; fallback: nowhere;"),
        (
            "base",
            "system: cyclic; symbols: x; range: 1 3; pad: 2 '_';",
        ),
        ("derived", "system: extends base; pad: 3 '.';"),
        (
            "cycle-a",
            "system: extends cycle-b; pad: 3 a; negative: '~';",
        ),
        ("cycle-b", "system: extends cycle-a; pad: 4 b;"),
        ("outside", "system: extends cycle-a; pad: 4 c;"),
        ("orphan", "system: extends nowhere; pad: 2 '0';"),
        ("lower-roman", "system: extends upper-roman;"),
    ];

    const EXPECTED: &[(&str, i32, &str)] = &[
        ("cyc", 1, "a"),
        ("cyc", 4, "a"),
        ("cyc", 0, "c"),
        ("cyc", -1, "b"),
        ("fix", 2, "b"),
        ("fix", 3, "3"),
        ("fix5", 5, "a"),
        ("fix5", 1, "1"),
        ("sym", 2, "+"),
        ("sym", 5, "***"),
        ("sym", 0, "0"),
        ("alpha", 2, "y"),
        ("alpha", 3, "xx"),
        ("alpha", 6, "yy"),
        ("num", 0, "o"),
        ("num", 5, "ioi"),
        ("num", -2, "-io"),
        ("add", 13, "vivii"),
        ("add", 0, "0"),
        ("zero", 0, "nil"),
        ("zero", 10, "vv"),
        ("zero", 7, "7"),
        ("neg", -2, "(10)"),
        ("neg", i32::MIN, "(10000000000000000000000000000000)"),
        ("pad", 7, "0007"),
        ("pad", 12345, "12345"),
        ("pad", -7, "-007"),
        ("pad", -1234, "-1234"),
        ("both", -7, "(007)"),
        ("both", 7, "00007"),
        ("mark", 7, "e\u{301}e\u{301}7"),
        ("few", 2, "x"),
        ("few", 3, "III"),
        ("few", 9, "x"),
        ("loop-a", 2, "b"),
        ("loop-a", 3, "3"),
        ("lost", 2, "2"),
        ("derived", 1, "..x"),
        ("derived", 4, "4"),
        ("outside", -1, "~cc1"),
        ("cycle-a", -1, "~a1"),
        ("cycle-b", -1, "-bb1"),
        ("lower-roman", 4, "IV"),
        ("wide", 4001, "MMMMI"),
        ("below", 0, "nil"),
        ("below", 10, "vv"),
    ];

    fn document(rules: &[(&str, &str)]) -> Document {
        let css: String = rules
            .iter()
            .map(|(name, block)| format!("@counter-style {name} {{ {block} }}"))
            .collect();
        let mut doc = Document::from_html(&format!(
            "<!doctype html><html><head><style>{css}</style></head><body></body></html>"
        ));
        doc.resolve_styles();
        doc
    }

    #[test]
    fn sand_rules_match_stylo_rules() {
        let doc = document(RULES);
        let root = doc.root();
        let mut stylo = AuthorCounterStyles::new(&doc);
        let mut lookup = |name: &str, _: NodeId| {
            let (_, block) = RULES.iter().find(|(key, _)| *key == name)?;
            Some((root, parse(name, block)?))
        };
        let mut sand = SandAuthorCounterStyles::new(root, &mut lookup);
        for &(name, value, text) in EXPECTED {
            let reference = CounterStyleRef::Name(name.to_owned());
            let actual = sand.format(&reference, root, value);
            assert_eq!(actual, text, "sand {name} {value}");
            let expected = stylo.format(&reference, root, value);
            assert_eq!(actual, expected, "stylo {name} {value}");
        }
        for &(name, value, text) in &[("affix", 1, "0x! "), ("keep", 1, "x. ")] {
            let reference = CounterStyleRef::Name(name.to_owned());
            let sand_style = sand.find(&reference, root).expect("sand style");
            assert_eq!(
                sand.format_marker(&sand_style, value),
                text,
                "sand marker {name}"
            );
            let stylo_style = stylo.find(&reference, root).expect("stylo style");
            assert_eq!(
                stylo.format_marker(&stylo_style, value),
                text,
                "stylo marker {name}"
            );
        }
    }

    #[test]
    fn symbols_function_keeps_its_system_and_symbols() {
        let expected = CounterStyleRef::Symbols {
            system: SymbolsSystem::Cyclic,
            symbols: Box::new(["*".to_owned(), "+".to_owned()]),
        };
        let cyclic = parse_counter_style_ref("symbols(cyclic '*' \"+\")");
        assert_eq!(cyclic, expected);
        let default = CounterStyleRef::Symbols {
            system: SymbolsSystem::Symbolic,
            symbols: Box::new(["a".to_owned()]),
        };
        assert_eq!(parse_counter_style_ref("symbols('a')"), default);
        let name = parse_counter_style_ref("lower-roman");
        assert_eq!(name, CounterStyleRef::Name("lower-roman".to_owned()));
    }
}
