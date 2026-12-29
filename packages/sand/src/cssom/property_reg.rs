// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Typed custom property syntax parsing and validation.

#![forbid(unsafe_code)]

use crate::inline_vec::InlineVec;

use crate::computed::bg_filters::{parse_background_images, BgImage};
use crate::computed::shapes::{parse_url, split_tokens, Sep};
use crate::computed::shadows_transforms::parse_transform_list;
use crate::conditional::{parse_resolution, split_top_level};
use crate::limits::StyleLimits;
use crate::properties::ext::syntax::{is_reserved_ident, parse_string_text};
use crate::syntax::tokenizer::{unescape_css, with_tokens};
use crate::values::calc::{eval_time, parse_length_or_pct, EvalContext, ResolvedLengthPct};

/// Supported syntax data types.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyntaxType {
    Length,
    Number,
    Percentage,
    LengthPercentage,
    String,
    Color,
    Image,
    Url,
    Integer,
    Angle,
    Time,
    Resolution,
    TransformFunction,
    TransformList,
    CustomIdent,
}

/// How a syntax component accepts multiple values.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Multiplier {
    Single,
    Space,
    Comma,
}

/// One parsed syntax component, borrowed for validation and computation.
#[derive(Clone, Copy)]
pub(crate) enum ComponentRef<'a> {
    Type(SyntaxType),
    Keyword(&'a str),
}

/// The first syntax component that matched a value.
#[derive(Clone, Copy)]
pub(crate) struct MatchedComponent;

#[derive(Clone, Debug, Eq, PartialEq)]
enum SyntaxItem {
    Type(SyntaxType),
    Keyword(Box<str>),
}

impl SyntaxItem {
    fn borrowed(&self) -> ComponentRef<'_> {
        match self {
            Self::Type(kind) => ComponentRef::Type(*kind),
            Self::Keyword(keyword) => ComponentRef::Keyword(keyword),
        }
    }
}

/// One component of a choice or list syntax string.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyntaxComponent {
    item: SyntaxItem,
    multiplier: Multiplier,
}

/// Parsed syntax definition.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PropertySyntax {
    Universal,
    Simple(SyntaxType),
    Complex(Box<[SyntaxComponent]>),
}

impl PropertySyntax {
    /// Whether any alternative is `<url>`.
    pub(crate) fn has_url(&self) -> bool {
        match self {
            Self::Universal => false,
            Self::Simple(kind) => *kind == SyntaxType::Url,
            Self::Complex(components) => components
                .iter()
                .any(|component| component.item == SyntaxItem::Type(SyntaxType::Url)),
        }
    }
}

pub(crate) fn validate_value(syntax: &PropertySyntax, value: &str, limits: &StyleLimits) -> bool {
    validate_and_match(syntax, value, limits).is_some()
}

/// Validate `value` against `syntax` and return the matched component, `None` for `*`.
fn validate_and_match(
    syntax: &PropertySyntax,
    value: &str,
    limits: &StyleLimits,
) -> Option<Option<MatchedComponent>> {
    let value = value.trim();
    with_tokens(value, limits, |tokens| {
        if matches!(syntax, PropertySyntax::Universal) {
            return Some(None);
        }
        (tokens.len() > 1)
            .then(|| matching_component(syntax, value, limits))
            .flatten()
            .map(Some)
    })
}

/// Parse a syntax definition that is already decoded, as in attr()'s `type()`.
pub(crate) fn parse_syntax_text(text: &str) -> Option<PropertySyntax> {
    let text = text.trim();
    if text == "*" {
        return Some(PropertySyntax::Universal);
    }
    if text.is_empty() {
        return None;
    }
    let parts = split_top_level(text, |_, _, ch| (ch == '|').then_some(1));
    let mut components = Vec::with_capacity(parts.len());
    for part in parts {
        let part = part.trim();
        if part.is_empty() {
            return None;
        }
        let (item, multiplier) = parse_component(part)?;
        components.push(SyntaxComponent { item, multiplier });
    }
    if components.len() == 1 && components[0].multiplier == Multiplier::Single {
        return match components.remove(0).item {
            SyntaxItem::Type(kind) => Some(PropertySyntax::Simple(kind)),
            item => {
                let component = SyntaxComponent {
                    item,
                    multiplier: Multiplier::Single,
                };
                Some(PropertySyntax::Complex(vec![component].into_boxed_slice()))
            }
        };
    }
    Some(PropertySyntax::Complex(components.into_boxed_slice()))
}

fn parse_component(text: &str) -> Option<(SyntaxItem, Multiplier)> {
    let (body, multiplier) = match text.as_bytes().last().copied() {
        Some(b'+') => (&text[..text.len() - 1], Multiplier::Space),
        Some(b'#') => (&text[..text.len() - 1], Multiplier::Comma),
        _ => (text, Multiplier::Single),
    };
    if body.is_empty() {
        return None;
    }
    let item = if body.starts_with('<') {
        let kind = parse_data_type(body)?;
        if multiplier != Multiplier::Single && kind == SyntaxType::TransformList {
            return None;
        }
        SyntaxItem::Type(kind)
    } else {
        let ident = unescape_css(body);
        if !valid_custom_ident(ident.as_ref()) {
            return None;
        }
        SyntaxItem::Keyword(ident.into_owned().into_boxed_str())
    };
    Some((item, multiplier))
}

fn parse_data_type(text: &str) -> Option<SyntaxType> {
    let kinds = [
        ("<length>", SyntaxType::Length),
        ("<number>", SyntaxType::Number),
        ("<percentage>", SyntaxType::Percentage),
        ("<length-percentage>", SyntaxType::LengthPercentage),
        ("<string>", SyntaxType::String),
        ("<color>", SyntaxType::Color),
        ("<image>", SyntaxType::Image),
        ("<url>", SyntaxType::Url),
        ("<integer>", SyntaxType::Integer),
        ("<angle>", SyntaxType::Angle),
        ("<time>", SyntaxType::Time),
        ("<resolution>", SyntaxType::Resolution),
        ("<transform-function>", SyntaxType::TransformFunction),
        ("<transform-list>", SyntaxType::TransformList),
        ("<custom-ident>", SyntaxType::CustomIdent),
    ];
    kinds
        .iter()
        .find(|(name, _)| *name == text)
        .map(|&(_, kind)| kind)
}

pub(crate) fn matching_component(
    syntax: &PropertySyntax,
    value: &str,
    limits: &StyleLimits,
) -> Option<MatchedComponent> {
    let value = value.trim();
    let check = |item: ComponentRef<'_>, multiplier: Multiplier| {
        item_matches(item, multiplier, value, limits).then_some(MatchedComponent)
    };
    match syntax {
        PropertySyntax::Universal => None,
        PropertySyntax::Simple(kind) => check(ComponentRef::Type(*kind), Multiplier::Single),
        PropertySyntax::Complex(components) => {
            // Single-item keywords compare one unescaped copy of the value.
            let mut unescaped = None;
            components.iter().find_map(|component| {
                let item = component.item.borrowed();
                let matched = match (item, component.multiplier) {
                    (ComponentRef::Keyword(keyword), Multiplier::Single) => {
                        unescaped
                            .get_or_insert_with(|| unescape_css(value))
                            .as_ref()
                            == keyword
                    }
                    _ => item_matches(item, component.multiplier, value, limits),
                };
                matched.then_some(MatchedComponent)
            })
        }
    }
}

fn item_matches(
    item: ComponentRef<'_>,
    multiplier: Multiplier,
    value: &str,
    limits: &StyleLimits,
) -> bool {
    if multiplier == Multiplier::Single {
        return valid_item(item, value, limits);
    }
    list_items(value, multiplier, limits).is_some_and(|items| {
        items
            .iter()
            .all(|part| valid_item(item, part.trim_ascii(), limits))
    })
}

pub(crate) fn list_items<'a>(
    value: &'a str,
    multiplier: Multiplier,
    limits: &StyleLimits,
) -> Option<InlineVec<&'a str, 4>> {
    let (sep, keep_empty) = match multiplier {
        Multiplier::Space => (Sep::Whitespace, false),
        Multiplier::Comma => (Sep::Comma, true),
        Multiplier::Single => return None,
    };
    let items = split_tokens(value.trim_ascii(), sep, limits, keep_empty)?;
    if items.is_empty() || items.iter().any(|part| part.trim_ascii().is_empty()) {
        return None;
    }
    Some(items)
}

fn valid_item(item: ComponentRef<'_>, value: &str, limits: &StyleLimits) -> bool {
    match item {
        ComponentRef::Keyword(keyword) => unescape_css(value).as_ref() == keyword,
        ComponentRef::Type(kind) => valid_type(kind, value, limits),
    }
}

fn valid_type(kind: SyntaxType, value: &str, limits: &StyleLimits) -> bool {
    let ctx = EvalContext::default();
    match kind {
        SyntaxType::Length => valid_length(value, limits, false),
        SyntaxType::Number => parse_number(value).is_some(),
        SyntaxType::Percentage => value
            .strip_suffix('%')
            .is_some_and(|number| parse_number(number).is_some()),
        SyntaxType::LengthPercentage => valid_length(value, limits, true),
        SyntaxType::String => parse_string_text(value).is_some(),
        SyntaxType::Color => {
            crate::values::color::parse_specified_color(value, &ctx, limits).is_some()
        }
        SyntaxType::Image => {
            parse_background_images(value, &ctx, false, limits).is_some_and(|images| {
                images.len() == 1 && !matches!(images.first(), Some(BgImage::None))
            })
        }
        SyntaxType::Url => parse_url(value).is_some(),
        SyntaxType::Integer => value.parse::<i64>().is_ok(),
        SyntaxType::Angle => valid_angle(value),
        SyntaxType::Time => eval_time(value, &ctx, limits).is_some(),
        SyntaxType::Resolution => parse_resolution(value).is_some(),
        SyntaxType::TransformFunction => {
            parse_transform_list(value, &ctx, limits).is_some_and(|ops| ops.len() == 1)
        }
        SyntaxType::TransformList => parse_transform_list(value, &ctx, limits).is_some(),
        SyntaxType::CustomIdent => valid_custom_ident(unescape_css(value).as_ref()),
    }
}

fn parse_number(value: &str) -> Option<f32> {
    let number: f32 = value.parse().ok()?;
    number.is_finite().then_some(number)
}

fn valid_length(value: &str, limits: &StyleLimits, allow_pct: bool) -> bool {
    let ctx = EvalContext::default();
    match parse_length_or_pct(value, &ctx, limits) {
        Some(ResolvedLengthPct::Px(_)) => true,
        Some(ResolvedLengthPct::Pct(_)) => allow_pct,
        Some(ResolvedLengthPct::Calc { pct, .. }) => allow_pct || pct == 0.0,
        None => false,
    }
}

fn valid_angle(value: &str) -> bool {
    let end = value
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | 'e' | 'E')))
        .unwrap_or(value.len());
    let (Some(number), Some(unit)) = (value.get(..end), value.get(end..)) else {
        return false;
    };
    let unit = unit.to_ascii_lowercase();
    let valid_unit = ["deg", "rad", "grad", "turn"].contains(&unit.as_str());
    parse_number(number).is_some() && valid_unit
}

fn ident_start_char(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || !c.is_ascii()
}

fn ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii()
}

fn valid_custom_ident(value: &str) -> bool {
    if matches!(value, "-" | "--") || is_reserved_ident(value) {
        return false;
    }
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let starts_ok = if first == '-' {
        chars
            .next()
            .is_some_and(|c| ident_start_char(c) || c == '-')
    } else {
        ident_start_char(first)
    };
    starts_ok && chars.all(ident_char)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_syntax_lists_choices_and_rejects_invalid_strings() {
        let valid = [
            ("*", "a"),
            ("<length>+", "2px 8px"),
            ("<length>#", "2px, 8px"),
            ("<length> | auto", "auto"),
            ("auto | <length>", "2px"),
            ("small | medium", "small"),
            ("<length>+ | <percentage>", "2px 8px"),
            ("<color>#", "red, blue"),
            ("<string>", "'x'"),
            ("<image>", "image-set(url(a) 1x)"),
            ("<url>", "url(a)"),
            ("<time>", "2s"),
            ("<resolution>", "10dpi"),
            ("<transform-function>", "translateX(2px)"),
            ("<transform-list>", "scale(2) rotate(90deg)"),
            ("<transform-list>", "none"),
            ("<custom-ident>", "ease-in"),
            ("<integer>", "-109"),
            ("<angle>", "10deg"),
            ("<number>", "2.5"),
        ];
        for (syntax, _) in valid {
            assert!(parse_syntax_text(syntax).is_some(), "{syntax}");
        }
        let invalid = [
            "",
            "|",
            "<length>++",
            "<foo>",
            "<transform-list>+",
            "initial",
            "<length> |",
        ];
        for syntax in invalid {
            assert!(parse_syntax_text(syntax).is_none(), "{syntax:?}");
        }
        assert!(parse_syntax_text("<length>").is_some());
    }

    #[test]
    fn validates_component_values_and_multipliers() {
        let limits = StyleLimits::default();
        let cases: [(&str, &str, bool); 29] = [
            ("<length>+", "2px 8px", true),
            ("<length>+", "2px, 8px", false),
            ("<length>#", "2px, 8px", true),
            ("<length>#", "2px 8px", false),
            ("<length> | auto", "auto", true),
            ("auto | <length>", "2px", true),
            ("small | medium", "medium", true),
            ("small | medium", "large", false),
            ("<length>+ | <percentage>", "2px 8px", true),
            ("<percentage> | <length>+", "10%", true),
            ("<string>", "'x'", true),
            ("<string>", "1px", false),
            ("<image>", "url(a)", true),
            ("<image>", "none", false),
            ("<url>", "url(a)", true),
            ("<url>", "banana.png", false),
            ("<time>", "2s", true),
            ("<time>", "2px", false),
            ("<resolution>", "10dpi", true),
            ("<resolution>", "-5dppx", false),
            ("<transform-function>", "translateX(2px)", true),
            ("<transform-function>", "scale()", false),
            ("<transform-function>", "none", false),
            ("<transform-list>", "scale(2) rotate(90deg)", true),
            ("<transform-list>", "none", true),
            ("<transform-list>", "b", false),
            ("<integer>", "-109", true),
            ("<angle>", "10deg", true),
            ("<custom-ident>", "ease-in", true),
        ];
        for (syntax, value, expected) in cases {
            let parsed = parse_syntax_text(syntax).expect(syntax);
            assert_eq!(
                validate_value(&parsed, value, &limits),
                expected,
                "{syntax} {value}"
            );
        }
    }

    #[test]
    fn string_values_are_exactly_one_string_token() {
        let limits = StyleLimits::default();
        let ok =
            |value| validate_value(&PropertySyntax::Simple(SyntaxType::String), value, &limits);
        assert!(ok("\"x\""));
        assert!(ok("'a b'"));
        assert!(!ok("\"x\"; } .b { color: red }"));
        assert!(!ok("\"x\" \"y\""));
        assert!(!ok("x"));
        assert!(!ok("\"x"));
    }
}
