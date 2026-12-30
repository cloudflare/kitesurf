// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Typed parser for the descriptors of `@counter-style` rules.

use crate::ascii::{eq_ci, eq_ci_any};
use crate::limits::StyleLimits;
use crate::syntax::{normalize_value, parse_declaration_list, tokenize, unescape_css, Token, TokenKind};

/// Names that cannot be the name of an `@counter-style` rule.
const RESERVED_NAMES: [&str; 7] = [
    "none",
    "decimal",
    "disc",
    "circle",
    "square",
    "disclosure-open",
    "disclosure-closed",
];

/// Keywords excluded from every `<custom-ident>`.
const EXCLUDED_IDENTS: [&str; 6] = [
    "initial",
    "inherit",
    "unset",
    "revert",
    "revert-layer",
    "default",
];

/// A parsed `@counter-style` rule with omitted descriptors at their initial values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CounterStyle {
    pub name: String,
    pub system: System,
    pub negative: (String, String),
    pub prefix: String,
    pub suffix: String,
    pub range: Vec<(CounterBound, CounterBound)>,
    pub pad: (usize, String),
    pub fallback: Option<String>,
    pub symbols: Vec<String>,
    pub additive_symbols: Vec<(i32, String)>,
}

/// The `system` descriptor; `fixed` defaults to a first symbol value of one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum System {
    Cyclic,
    Fixed(i32),
    Symbolic,
    Alphabetic,
    Numeric,
    Additive,
    Extends(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CounterBound {
    Integer(i32),
    Infinite,
}

pub fn parse(name: &str, block: &str) -> Option<CounterStyle> {
    let limits = StyleLimits::default();
    let name = parse_rule_name(name, &limits)?;
    let mut style = CounterStyle::initial(name);
    for decl in parse_declaration_list(block, &limits) {
        if decl.important {
            continue;
        }
        let name = decl.name_span.slice(block);
        let value = normalize_value(decl.value_span.slice(block));
        let tokens = value_tokens(&value, &limits);
        apply_descriptor(&mut style, name, &value, &tokens);
    }
    let valid = match &style.system {
        System::Cyclic | System::Fixed(_) | System::Symbolic => !style.symbols.is_empty(),
        System::Alphabetic | System::Numeric => style.symbols.len() >= 2,
        System::Additive => !style.additive_symbols.is_empty(),
        System::Extends(_) => style.symbols.is_empty() && style.additive_symbols.is_empty(),
    };
    valid.then_some(style)
}

impl CounterStyle {
    fn initial(name: String) -> Self {
        Self {
            name,
            system: System::Symbolic,
            negative: ("-".to_owned(), String::new()),
            prefix: String::new(),
            suffix: ". ".to_owned(),
            range: Vec::new(),
            pad: (0, String::new()),
            fallback: None,
            symbols: Vec::new(),
            additive_symbols: Vec::new(),
        }
    }
}

fn value_tokens(src: &str, limits: &StyleLimits) -> Vec<Token> {
    let mut tokens = tokenize(src, limits);
    tokens.retain(|token| !matches!(token.kind, TokenKind::Whitespace | TokenKind::Eof));
    tokens
}

fn ident(token: &Token, src: &str) -> Option<String> {
    (token.kind == TokenKind::Ident).then(|| unescape_css(token.span.slice(src)).into_owned())
}

fn parse_rule_name(src: &str, limits: &StyleLimits) -> Option<String> {
    let tokens = value_tokens(src, limits);
    let [token] = tokens.as_slice() else {
        return None;
    };
    let name = ident(token, src)?;
    (!eq_ci_any(&name, &EXCLUDED_IDENTS) && !eq_ci_any(&name, &RESERVED_NAMES)).then_some(name)
}

fn parse_reference(token: &Token, src: &str) -> Option<String> {
    let name = ident(token, src)?;
    (!eq_ci_any(&name, &EXCLUDED_IDENTS) && !eq_ci(&name, "none")).then_some(name)
}

macro_rules! set {
    ($style:ident, $field:ident, $value:expr) => {
        if let Some(value) = $value {
            $style.$field = value;
        }
    };
}

fn apply_descriptor(style: &mut CounterStyle, name: &str, src: &str, tokens: &[Token]) {
    let name = unescape_css(name).to_ascii_lowercase();
    match name.as_str() {
        "system" => set!(style, system, parse_system(src, tokens)),
        "negative" => set!(style, negative, parse_negative(src, tokens)),
        "prefix" => set!(style, prefix, parse_symbol(src, tokens)),
        "suffix" => set!(style, suffix, parse_symbol(src, tokens)),
        "range" => set!(style, range, parse_range(src, tokens)),
        "pad" => set!(style, pad, parse_pair(src, tokens)),
        "fallback" => {
            if let [token] = tokens {
                if let Some(fallback) = parse_reference(token, src) {
                    style.fallback = Some(fallback);
                }
            }
        }
        "symbols" => set!(style, symbols, parse_symbols(src, tokens)),
        "additive-symbols" => set!(style, additive_symbols, parse_additive(src, tokens)),
        _ => {}
    }
}

fn parse_system(src: &str, tokens: &[Token]) -> Option<System> {
    let [first, rest @ ..] = tokens else {
        return None;
    };
    let keyword = ident(first, src)?.to_ascii_lowercase();
    match (keyword.as_str(), rest) {
        ("cyclic", []) => Some(System::Cyclic),
        ("numeric", []) => Some(System::Numeric),
        ("alphabetic", []) => Some(System::Alphabetic),
        ("symbolic", []) => Some(System::Symbolic),
        ("additive", []) => Some(System::Additive),
        ("fixed", []) => Some(System::Fixed(1)),
        ("fixed", [value]) => integer(value, src).map(System::Fixed),
        ("extends", [name]) => parse_reference(name, src).map(System::Extends),
        _ => None,
    }
}

fn parse_negative(src: &str, tokens: &[Token]) -> Option<(String, String)> {
    if tokens.len() > 2 {
        return None;
    }
    let before = symbol(tokens.first()?, src)?;
    let after = match tokens.get(1) {
        Some(token) => symbol(token, src)?,
        None => String::new(),
    };
    Some((before, after))
}

fn symbol(token: &Token, src: &str) -> Option<String> {
    if token.kind == TokenKind::String {
        let raw = token.span.slice(src);
        let quote = char::from(*raw.as_bytes().first()?);
        if !matches!(quote, '"' | '\'') {
            return None;
        }
        let inner = raw.strip_prefix(quote)?.strip_suffix(quote)?;
        return Some(unescape_css(inner).into_owned());
    }
    let name = ident(token, src)?;
    (!eq_ci_any(&name, &EXCLUDED_IDENTS)).then_some(name)
}

fn parse_symbol(src: &str, tokens: &[Token]) -> Option<String> {
    let [token] = tokens else {
        return None;
    };
    symbol(token, src)
}

fn parse_symbols(src: &str, tokens: &[Token]) -> Option<Vec<String>> {
    if tokens.is_empty() {
        return None;
    }
    tokens.iter().map(|token| symbol(token, src)).collect()
}

fn parse_range(src: &str, tokens: &[Token]) -> Option<Vec<(CounterBound, CounterBound)>> {
    if let [token] = tokens {
        let auto = ident(token, src).is_some_and(|name| eq_ci(&name, "auto"));
        return auto.then(Vec::new);
    }
    let mut ranges = Vec::new();
    for part in tokens.split(|token| token.kind == TokenKind::Comma) {
        let [start, end] = part else {
            return None;
        };
        let (start, end) = (bound(start, src)?, bound(end, src)?);
        if !ordered(&start, &end) {
            return None;
        }
        ranges.push((start, end));
    }
    Some(ranges)
}

fn bound(token: &Token, src: &str) -> Option<CounterBound> {
    if ident(token, src).is_some_and(|name| eq_ci(&name, "infinite")) {
        return Some(CounterBound::Infinite);
    }
    integer(token, src).map(CounterBound::Integer)
}

fn ordered(start: &CounterBound, end: &CounterBound) -> bool {
    match (start, end) {
        (CounterBound::Integer(start), CounterBound::Integer(end)) => start <= end,
        _ => true,
    }
}

fn integer(token: &Token, src: &str) -> Option<i32> {
    let int = matches!(token.kind, TokenKind::Number { is_int: true, .. });
    int.then(|| token.span.slice(src).parse().ok()).flatten()
}

fn parse_pair(src: &str, tokens: &[Token]) -> Option<(usize, String)> {
    let [first, second] = tokens else {
        return None;
    };
    let length = integer(first, src).and_then(|n| usize::try_from(n).ok());
    if let (Some(length), Some(symbol)) = (length, symbol(second, src)) {
        return Some((length, symbol));
    }
    let length = integer(second, src).and_then(|n| usize::try_from(n).ok())?;
    Some((length, symbol(first, src)?))
}

fn parse_additive(src: &str, tokens: &[Token]) -> Option<Vec<(i32, String)>> {
    let mut symbols: Vec<(i32, String)> = Vec::new();
    for part in tokens.split(|token| token.kind == TokenKind::Comma) {
        let (weight, symbol) = parse_pair(src, part)?;
        let weight = i32::try_from(weight).ok()?;
        if symbols.last().is_some_and(|&(prev, _)| prev <= weight) {
            return None;
        }
        symbols.push((weight, symbol));
    }
    (!symbols.is_empty()).then_some(symbols)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(name: &str, block: &str) -> CounterStyle {
        parse(name, block).unwrap()
    }

    #[test]
    fn parses_each_system() {
        let cyclic = style("cyc", "system: cyclic; symbols: a b;");
        assert_eq!(cyclic.system, System::Cyclic);
        assert_eq!(cyclic.symbols, ["a", "b"]);
        assert_eq!(cyclic.suffix, ". ");
        assert_eq!(cyclic.negative, ("-".into(), String::new()));
        assert_eq!(
            style("fix", "system: fixed 5; symbols: a;").system,
            System::Fixed(5)
        );
        assert_eq!(
            style("fix1", "system: fixed; symbols: a;").system,
            System::Fixed(1)
        );
        assert_eq!(style("sym", "symbols: '*' '+';").system, System::Symbolic);
        assert_eq!(
            style("alpha", "system: alphabetic; symbols: x y;").system,
            System::Alphabetic
        );
        assert_eq!(
            style("num", "system: numeric; symbols: o i;").system,
            System::Numeric
        );
        let add = style("add", "system: additive; additive-symbols: 6 vi, 5 v, 1 i;");
        assert_eq!(add.system, System::Additive);
        assert_eq!(
            add.additive_symbols,
            [(6, "vi".into()), (5, "v".into()), (1, "i".into())]
        );
        assert_eq!(
            style("ext", "system: extends decimal;").system,
            System::Extends("decimal".into())
        );
    }

    #[test]
    fn invalid_rules_are_rejected() {
        for (name, block) in [
            ("decimal", "symbols: a;"),
            ("disc", "symbols: a;"),
            ("none", "symbols: a;"),
            ("inherit", "symbols: a;"),
            ("no-symbols", "system: cyclic;"),
            ("one-alpha", "system: alphabetic; symbols: a;"),
            ("one-num", "system: numeric; symbols: o;"),
            ("no-add", "system: additive;"),
            ("bad-add", "system: additive; additive-symbols: 5 v, 5 x;"),
            ("bad-add2", "system: additive; additive-symbols: 1 i, 5 v;"),
            ("ext-sym", "system: extends decimal; symbols: a;"),
            ("ext-add", "system: extends decimal; additive-symbols: 1 a;"),
        ] {
            assert!(parse(name, block).is_none(), "{name}");
        }
    }

    #[test]
    fn descriptors_parse_and_bad_ones_drop_alone() {
        let full = style(
            "full",
            "negative: '(' ')'; prefix: '['; suffix: ']'; range: -1 2, 5 infinite;\
             pad: 4 '0'; fallback: lower-roman; system: numeric; symbols: '0' '1';",
        );
        assert_eq!(full.negative, ("(".into(), ")".into()));
        assert_eq!((full.prefix.as_str(), full.suffix.as_str()), ("[", "]"));
        assert_eq!(
            full.range,
            [
                (CounterBound::Integer(-1), CounterBound::Integer(2)),
                (CounterBound::Integer(5), CounterBound::Infinite),
            ]
        );
        assert_eq!(full.pad, (4, "0".into()));
        assert_eq!(full.fallback.as_deref(), Some("lower-roman"));
        assert!(style("auto", "symbols: a; range: auto;").range.is_empty());
        assert_eq!(
            style("open", "symbols: a; range: infinite 5;").range,
            [(CounterBound::Infinite, CounterBound::Integer(5))]
        );
        let bad = style(
            "bad",
            "system: numeric; symbols: o i; pad: -1 x; range: 5 1;\
             negative: ; prefix: ; fallback: none; system: bogus;",
        );
        assert_eq!(bad.system, System::Numeric);
        assert_eq!(bad.symbols, ["o", "i"]);
        assert_eq!(bad.pad, (0, String::new()));
        assert!(bad.range.is_empty());
        assert_eq!(bad.negative, ("-".into(), String::new()));
        assert_eq!(bad.prefix, "");
        assert_eq!(bad.fallback, None);
        let order = style("order", "pad: '0' 3; symbols: a;");
        assert_eq!(order.pad, (3, "0".into()));
    }

    #[test]
    fn later_duplicates_win_and_symbol_kinds_parse() {
        let dup = style(
            "dup",
            "system: cyclic; system: fixed 5; symbols: a; symbols: \"x\\41 \" y;",
        );
        assert_eq!(dup.system, System::Fixed(5));
        assert_eq!(dup.symbols, ["xA", "y"]);
        let kinds = style("kinds", "symbols: 'one' two \"three\";");
        assert_eq!(kinds.symbols, ["one", "two", "three"]);
    }

    #[test]
    fn image_symbols_are_rejected() {
        assert!(parse("img", "symbols: url(x.png) a;").is_none());
        assert!(parse("img-fn", "symbols: linear-gradient(red, blue) a;").is_none());
    }
}
