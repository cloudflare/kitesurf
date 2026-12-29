// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Typed parser for the descriptors of `@counter-style` rules.

use crate::ascii::{eq_ci, eq_ci_any};
use crate::limits::StyleLimits;
use crate::properties::ext::value::{serialize_identifier, serialize_string};
use crate::syntax::{normalize_value, parse_declaration_list, tokenize, unescape_css, Token, TokenKind};
use crate::values::calc::eval_number;
use crate::values::EvalContext;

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
    pub negative: (Symbol, Option<Symbol>),
    pub prefix: Symbol,
    pub suffix: Symbol,
    pub range: Vec<(CounterBound, CounterBound)>,
    pub pad: (usize, Symbol),
    pub fallback: Option<String>,
    pub symbols: Vec<Symbol>,
    pub additive_symbols: Vec<(i32, Symbol)>,
    pub speak_as: SpeakAs,
    written: u16,
}

/// One `<symbol>`, keeping whether it was written as an identifier or a string.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Symbol {
    Ident(String),
    String(String),
}

impl Symbol {
    fn css(&self) -> String {
        let mut out = String::new();
        match self {
            Symbol::Ident(name) => serialize_identifier(name, &mut out),
            Symbol::String(text) => serialize_string(text, &mut out),
        }
        out
    }
}

/// The `speak-as` descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SpeakAs {
    Auto,
    Bullets,
    Numbers,
    Words,
    SpellOut,
    Name(String),
}

impl SpeakAs {
    fn css(&self) -> String {
        match self {
            SpeakAs::Auto => "auto".to_owned(),
            SpeakAs::Bullets => "bullets".to_owned(),
            SpeakAs::Numbers => "numbers".to_owned(),
            SpeakAs::Words => "words".to_owned(),
            SpeakAs::SpellOut => "spell-out".to_owned(),
            SpeakAs::Name(name) => ident_css(name),
        }
    }
}

fn ident_css(name: &str) -> String {
    let mut out = String::new();
    serialize_identifier(name, &mut out);
    out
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
    let style = parse_parts(name, block)?;
    style.is_valid().then_some(style)
}

/// Parse a rule even when its descriptors define no usable style.
pub fn parse_parts(name: &str, block: &str) -> Option<CounterStyle> {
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
        apply_descriptor(&mut style, name, &value, &tokens, &limits);
    }
    Some(style)
}

/// The rule name of an `@counter-style` prelude.
pub fn parse_name(src: &str) -> Option<String> {
    parse_rule_name(src, &StyleLimits::default())
}

impl CounterStyle {
    fn initial(name: String) -> Self {
        Self {
            name,
            system: System::Symbolic,
            negative: (Symbol::String("-".to_owned()), None),
            prefix: Symbol::String(String::new()),
            suffix: Symbol::String(". ".to_owned()),
            range: Vec::new(),
            pad: (0, Symbol::String(String::new())),
            fallback: None,
            symbols: Vec::new(),
            additive_symbols: Vec::new(),
            speak_as: SpeakAs::Auto,
            written: 0,
        }
    }

    /// Whether the rule wrote this descriptor, even when it wrote its initial value.
    pub fn writes(&self, name: &str) -> bool {
        descriptor_name(name)
            .map(descriptor_order)
            .is_some_and(|order| self.written & (1 << order) != 0)
    }

    /// Whether the descriptors define a usable counter style.
    pub fn is_valid(&self) -> bool {
        match &self.system {
            System::Cyclic | System::Fixed(_) | System::Symbolic => !self.symbols.is_empty(),
            System::Alphabetic | System::Numeric => self.symbols.len() >= 2,
            System::Additive => !self.additive_symbols.is_empty(),
            System::Extends(_) => self.symbols.is_empty() && self.additive_symbols.is_empty(),
        }
    }
}

fn value_tokens(src: &str, limits: &StyleLimits) -> Vec<Token> {
    let mut tokens = tokenize(src, limits);
    tokens.retain(|token| !matches!(token.kind, TokenKind::Whitespace | TokenKind::Eof));
    tokens
}

fn ident(token: &Token, src: &str) -> Option<String> {
    if token.kind == TokenKind::Delim('\\') && token.span.end as usize == src.len() {
        return Some("\u{FFFD}".to_owned());
    }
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
        match $value {
            Some(value) => {
                $style.$field = value;
                true
            }
            None => false,
        }
    };
}

fn apply_descriptor(
    style: &mut CounterStyle,
    name: &str,
    src: &str,
    tokens: &[Token],
    limits: &StyleLimits,
) {
    let name = unescape_css(name).to_ascii_lowercase();
    let applied = match name.as_str() {
        "system" => set!(style, system, parse_system(src, tokens)),
        "negative" => set!(style, negative, parse_negative(src, tokens)),
        "prefix" => set!(style, prefix, parse_symbol(src, tokens)),
        "suffix" => set!(style, suffix, parse_symbol(src, tokens)),
        "range" => set!(style, range, parse_range(src, tokens)),
        "pad" => set!(style, pad, parse_pair(src, tokens)),
        "fallback" => match parse_fallback(src, tokens) {
            Some(fallback) => {
                style.fallback = Some(fallback);
                true
            }
            None => false,
        },
        "symbols" => set!(style, symbols, parse_symbols(src, tokens)),
        "additive-symbols" => set!(style, additive_symbols, parse_additive(src, tokens, limits)),
        "speak-as" => set!(style, speak_as, parse_speak_as(src, tokens)),
        _ => false,
    };
    if applied {
        style.written |= 1 << descriptor_order(&name);
    }
}

fn parse_fallback(src: &str, tokens: &[Token]) -> Option<String> {
    let [token] = tokens else {
        return None;
    };
    parse_reference(token, src)
}

fn parse_speak_as(src: &str, tokens: &[Token]) -> Option<SpeakAs> {
    let [token] = tokens else {
        return None;
    };
    let name = ident(token, src)?;
    match name.to_ascii_lowercase().as_str() {
        "auto" => Some(SpeakAs::Auto),
        "bullets" => Some(SpeakAs::Bullets),
        "numbers" => Some(SpeakAs::Numbers),
        "words" => Some(SpeakAs::Words),
        "spell-out" => Some(SpeakAs::SpellOut),
        _ => parse_reference(token, src).map(SpeakAs::Name),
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

fn parse_negative(src: &str, tokens: &[Token]) -> Option<(Symbol, Option<Symbol>)> {
    if tokens.len() > 2 {
        return None;
    }
    let before = symbol(tokens.first()?, src)?;
    let after = match tokens.get(1) {
        Some(token) => Some(symbol(token, src)?),
        None => None,
    };
    Some((before, after))
}

fn symbol(token: &Token, src: &str) -> Option<Symbol> {
    if token.kind == TokenKind::String {
        let raw = token.span.slice(src);
        let quote = char::from(*raw.as_bytes().first()?);
        if !matches!(quote, '"' | '\'') {
            return None;
        }
        let inner = raw.strip_prefix(quote)?.strip_suffix(quote)?;
        return Some(Symbol::String(unescape_css(inner).into_owned()));
    }
    let name = ident(token, src)?;
    (!eq_ci_any(&name, &EXCLUDED_IDENTS)).then_some(Symbol::Ident(name))
}

fn parse_symbol(src: &str, tokens: &[Token]) -> Option<Symbol> {
    let [token] = tokens else {
        return None;
    };
    symbol(token, src)
}

fn parse_symbols(src: &str, tokens: &[Token]) -> Option<Vec<Symbol>> {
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

fn parse_pair(src: &str, tokens: &[Token]) -> Option<(usize, Symbol)> {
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

fn parse_additive(src: &str, tokens: &[Token], limits: &StyleLimits) -> Option<Vec<(i32, Symbol)>> {
    let mut symbols: Vec<(i32, Symbol)> = Vec::new();
    for part in tokens.split(|token| token.kind == TokenKind::Comma) {
        let (weight, symbol) = additive_pair(src, part, limits)?;
        if symbols.last().is_some_and(|(prev, _)| *prev <= weight) {
            return None;
        }
        symbols.push((weight, symbol));
    }
    (!symbols.is_empty()).then_some(symbols)
}

fn additive_pair(src: &str, tokens: &[Token], limits: &StyleLimits) -> Option<(i32, Symbol)> {
    if let Some(pair) = calc_additive_pair(src, tokens, limits) {
        return Some(pair);
    }
    let (weight, symbol) = parse_pair(src, tokens)?;
    Some((i32::try_from(weight).ok()?, symbol))
}

/// A `calc()` weight is clamped to zero, while a literal negative integer stays invalid.
fn calc_additive_pair(src: &str, tokens: &[Token], limits: &StyleLimits) -> Option<(i32, Symbol)> {
    let [first, rest @ ..] = tokens else {
        return None;
    };
    if first.kind != TokenKind::Function {
        return None;
    }
    let mut depth = 1usize;
    let mut close = None;
    for (index, token) in rest.iter().enumerate() {
        match token.kind {
            TokenKind::Function | TokenKind::LParen => depth += 1,
            TokenKind::RParen => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    close = Some(index);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close?;
    let end = rest[close].span.end as usize;
    let text = src.get(first.span.start as usize..end)?;
    let value = eval_number(text, &EvalContext::default(), limits)?;
    let weight = value.round().clamp(0.0, f64::from(i32::MAX)) as i32;
    let [symbol_token] = &rest[close + 1..] else {
        return None;
    };
    Some((weight, symbol(symbol_token, src)?))
}

/// The canonical descriptor name, or `None` for an unknown one.
pub fn descriptor_name(name: &str) -> Option<&'static str> {
    match name.to_ascii_lowercase().as_str() {
        "system" => Some("system"),
        "negative" => Some("negative"),
        "prefix" => Some("prefix"),
        "suffix" => Some("suffix"),
        "range" => Some("range"),
        "pad" => Some("pad"),
        "fallback" => Some("fallback"),
        "symbols" => Some("symbols"),
        "additive-symbols" => Some("additive-symbols"),
        "speak-as" => Some("speak-as"),
        _ => None,
    }
}

/// The position of a descriptor in CSSOM serialization order.
pub fn descriptor_order(name: &str) -> usize {
    match name {
        "system" => 0,
        "negative" => 1,
        "prefix" => 2,
        "suffix" => 3,
        "range" => 4,
        "pad" => 5,
        "fallback" => 6,
        "symbols" => 7,
        "additive-symbols" => 8,
        _ => 9,
    }
}

/// Whether changing the descriptor decides if the rule defines a usable style.
pub fn decides_validity(name: &str) -> bool {
    matches!(name, "system" | "symbols" | "additive-symbols")
}

/// Parse and canonicalize one descriptor value.
pub fn descriptor_css(name: &str, value: &str) -> Option<String> {
    let name = descriptor_name(name)?;
    let limits = StyleLimits::default();
    let normalized = normalize_value(value);
    let tokens = value_tokens(&normalized, &limits);
    match name {
        "system" => parse_system(&normalized, &tokens).map(system_css),
        "negative" => parse_negative(&normalized, &tokens).map(negative_css),
        "prefix" | "suffix" => parse_symbol(&normalized, &tokens).map(|symbol| symbol.css()),
        "symbols" => parse_symbols(&normalized, &tokens).map(|symbols| symbols_css(&symbols)),
        "range" => range_css(&normalized, &tokens),
        "additive-symbols" => {
            parse_additive(&normalized, &tokens, &limits).map(|s| additive_css(&s))
        }
        "speak-as" => parse_speak_as(&normalized, &tokens).map(|s| s.css()),
        _ => None,
    }
}

fn system_css(system: System) -> String {
    match system {
        System::Cyclic => "cyclic".to_owned(),
        System::Fixed(value) if value == 1 => "fixed".to_owned(),
        System::Fixed(value) => format!("fixed {value}"),
        System::Symbolic => "symbolic".to_owned(),
        System::Alphabetic => "alphabetic".to_owned(),
        System::Numeric => "numeric".to_owned(),
        System::Additive => "additive".to_owned(),
        System::Extends(name) => format!("extends {}", ident_css(&name)),
    }
}

fn negative_css((first, second): (Symbol, Option<Symbol>)) -> String {
    let mut out = first.css();
    if let Some(second) = second {
        out.push(' ');
        out.push_str(&second.css());
    }
    out
}

fn range_css(src: &str, tokens: &[Token]) -> Option<String> {
    let ranges = parse_range(src, tokens)?;
    if ranges.is_empty() {
        return Some("auto".to_owned());
    }
    let parts: Vec<String> = ranges
        .iter()
        .map(|(start, end)| format!("{} {}", bound_css(start), bound_css(end)))
        .collect();
    Some(parts.join(", "))
}

fn bound_css(bound: &CounterBound) -> String {
    match bound {
        CounterBound::Integer(value) => value.to_string(),
        CounterBound::Infinite => "infinite".to_owned(),
    }
}

fn symbols_css(symbols: &[Symbol]) -> String {
    let parts: Vec<String> = symbols.iter().map(Symbol::css).collect();
    parts.join(" ")
}

fn additive_css(symbols: &[(i32, Symbol)]) -> String {
    let parts: Vec<String> = symbols
        .iter()
        .map(|(weight, symbol)| format!("{weight} {}", symbol.css()))
        .collect();
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(name: &str, block: &str) -> CounterStyle {
        parse(name, block).unwrap()
    }

    fn id(text: &str) -> Symbol {
        Symbol::Ident(text.to_owned())
    }

    fn string(text: &str) -> Symbol {
        Symbol::String(text.to_owned())
    }

    #[test]
    fn parses_each_system() {
        let cyclic = style("cyc", "system: cyclic; symbols: a b;");
        assert_eq!(cyclic.system, System::Cyclic);
        assert_eq!(cyclic.symbols, [id("a"), id("b")]);
        assert_eq!(cyclic.suffix, string(". "));
        assert_eq!(cyclic.negative, (string("-"), None));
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
            [(6, id("vi")), (5, id("v")), (1, id("i"))]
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
             pad: 4 '0'; fallback: lower-roman; system: numeric; symbols: '0' '1';\
             speak-as: numbers;",
        );
        assert_eq!(full.negative, (string("("), Some(string(")"))));
        assert_eq!(full.prefix, string("["));
        assert_eq!(full.suffix, string("]"));
        assert_eq!(
            full.range,
            [
                (CounterBound::Integer(-1), CounterBound::Integer(2)),
                (CounterBound::Integer(5), CounterBound::Infinite),
            ]
        );
        assert_eq!(full.pad, (4, string("0")));
        assert_eq!(full.fallback.as_deref(), Some("lower-roman"));
        assert_eq!(full.speak_as, SpeakAs::Numbers);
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
        assert_eq!(bad.symbols, [id("o"), id("i")]);
        assert_eq!(bad.pad, (0, string("")));
        assert!(bad.range.is_empty());
        assert_eq!(bad.negative, (string("-"), None));
        assert_eq!(bad.prefix, string(""));
        assert_eq!(bad.fallback, None);
        let order = style("order", "pad: '0' 3; symbols: a;");
        assert_eq!(order.pad, (3, string("0")));
    }

    #[test]
    fn later_duplicates_win_and_symbol_kinds_parse() {
        let dup = style(
            "dup",
            "system: cyclic; system: fixed 5; symbols: a; symbols: \"x\\41 \" y;",
        );
        assert_eq!(dup.system, System::Fixed(5));
        assert_eq!(dup.symbols, [string("xA"), id("y")]);
        let kinds = style("kinds", "symbols: 'one' two \"three\";");
        assert_eq!(kinds.symbols, [string("one"), id("two"), string("three")]);
    }

    #[test]
    fn image_symbols_are_rejected() {
        assert!(parse("img", "symbols: url(x.png) a;").is_none());
        assert!(parse("img-fn", "symbols: linear-gradient(red, blue) a;").is_none());
    }
}
