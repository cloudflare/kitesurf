// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! @property typed custom property registration and syntax validation.

#![forbid(unsafe_code)]

use rustc_hash::FxHashMap;

use crate::limits::StyleLimits;
use crate::properties::parse_css_wide;
use crate::syntax::tokenizer::with_tokens;
use crate::syntax::{parse_stylesheet, AtRule, Rule, Stylesheet};
use crate::values::{parse_color, parse_length_or_pct, EvalContext, ResolvedLengthPct};

/// Supported @property syntax families.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PropertySyntax {
    Universal,
    Length,
    Number,
    Percentage,
    LengthPercentage,
    Color,
    Integer,
    Angle,
    CustomIdent,
}

/// One registered typed custom property.
#[derive(Clone, Debug, PartialEq)]
pub struct PropertyRegistration {
    pub name: String,
    pub syntax: PropertySyntax,
    pub inherits: bool,
    pub initial_value: Option<String>,
}

/// Registry of parsed @property rules.
#[derive(Clone, Debug, Default)]
pub struct PropertyRegistry {
    regs: Vec<PropertyRegistration>,
    index: FxHashMap<String, usize>,
}

impl PropertyRegistry {
    pub fn parse_at_property_rules(src: &str, limits: &StyleLimits) -> Self {
        let sheet = parse_stylesheet(src, limits);
        let mut registry = Self::default();
        registry.register_from_stylesheet(src, &sheet);
        registry
    }

    pub fn register_from_stylesheet(&mut self, src: &str, sheet: &Stylesheet) {
        let rules = sheet.rules.iter().filter_map(|rule| match rule {
            Rule::At(at) if is_property_at_rule(src, at) => parse_one_property(src, sheet, at),
            _ => None,
        });
        rules.for_each(|reg| self.register(reg));
    }

    pub fn register(&mut self, reg: PropertyRegistration) {
        if let Some(&slot) = self.index.get(reg.name.as_str()) {
            self.regs[slot] = reg;
            return;
        }
        let slot = self.regs.len();
        self.index.insert(reg.name.clone(), slot);
        self.regs.push(reg);
    }

    pub fn get(&self, name: &str) -> Option<&PropertyRegistration> {
        let slot = *self.index.get(name.trim())?;
        self.regs.get(slot)
    }

    pub fn is_empty(&self) -> bool {
        self.regs.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, PropertyRegistration> {
        self.regs.iter()
    }

    pub fn validate_value(syntax: PropertySyntax, value: &str, limits: &StyleLimits) -> bool {
        let value = value.trim();
        with_tokens(value, limits, |tokens, truncated| {
            if truncated || tokens.len() <= 1 {
                return false;
            }
            match syntax {
                PropertySyntax::Universal => true,
                PropertySyntax::Length => valid_length(value, limits, false),
                PropertySyntax::Number => parse_number(value).is_some(),
                PropertySyntax::Percentage => value
                    .strip_suffix('%')
                    .is_some_and(|number| parse_number(number.trim()).is_some()),
                PropertySyntax::LengthPercentage => valid_length(value, limits, true),
                PropertySyntax::Color => parse_color(value, false).is_some(),
                PropertySyntax::Integer => value.parse::<i64>().is_ok(),
                PropertySyntax::Angle => valid_angle(value),
                PropertySyntax::CustomIdent => valid_custom_ident(value),
            }
        })
    }
}

fn is_property_at_rule(src: &str, at: &AtRule) -> bool {
    let raw = at.name_span.slice(src).trim();
    raw.strip_prefix('@')
        .unwrap_or(raw)
        .eq_ignore_ascii_case("property")
}

fn parse_one_property(src: &str, sheet: &Stylesheet, at: &AtRule) -> Option<PropertyRegistration> {
    let full = at.prelude_span.slice(src).trim();
    let name = full.strip_prefix("--").filter(|s| !s.is_empty())?;
    let start = at.decl_start as usize;
    let end = start.saturating_add(at.decl_len as usize);
    let end = end.min(sheet.decls.len());
    let decls = sheet.decls.get(start..end)?;
    let find = |key: &str| {
        decls
            .iter()
            .find(|d| d.name_span.slice(src).trim().eq_ignore_ascii_case(key))
    };
    let syntax = parse_syntax_value(find("syntax")?.value_span.slice(src))?;
    let inherits = parse_inherits(find("inherits")?.value_span.slice(src))?;
    let initial = find("initial-value").map(|d| d.value_span.slice(src).trim().to_owned());
    let mut prefixed = String::with_capacity(name.len() + 2);
    prefixed.push_str("--");
    prefixed.push_str(name);
    Some(PropertyRegistration {
        name: prefixed,
        syntax,
        inherits,
        initial_value: initial,
    })
}

fn parse_syntax_value(raw: &str) -> Option<PropertySyntax> {
    let trimmed = raw.trim();
    let unquoted = trimmed.trim_matches(|c| c == '"' || c == '\'');
    let lower = unquoted.trim().to_ascii_lowercase();
    match lower.as_str() {
        "*" => Some(PropertySyntax::Universal),
        "<length>" => Some(PropertySyntax::Length),
        "<number>" => Some(PropertySyntax::Number),
        "<percentage>" => Some(PropertySyntax::Percentage),
        "<length-percentage>" => Some(PropertySyntax::LengthPercentage),
        "<color>" => Some(PropertySyntax::Color),
        "<integer>" => Some(PropertySyntax::Integer),
        "<angle>" => Some(PropertySyntax::Angle),
        "<custom-ident>" => Some(PropertySyntax::CustomIdent),
        _ => None,
    }
}

fn parse_inherits(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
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
    let valid_unit = ["deg", "rad", "grad", "turn", ""].contains(&unit.as_str());
    parse_number(number).is_some_and(|n| valid_unit && (!unit.is_empty() || n == 0.0))
}

fn valid_custom_ident(value: &str) -> bool {
    let Some(first) = value.chars().next() else {
        return false;
    };
    let banned = matches!(value, "-" | "--") || parse_css_wide(value).is_some();
    let starts_ok = first.is_ascii_alphabetic() || first == '_' || first == '-';
    let body_ok = value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    !banned && starts_ok && body_ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_validates_property_registrations() {
        let limits = StyleLimits::default();
        let src = "@property --gap { syntax: \"<length>\"; inherits: true; initial-value: 0px; } \
                   @property --op { syntax: \"*\"; inherits: false; }";
        let registry = PropertyRegistry::parse_at_property_rules(src, &limits);
        let gap = registry.get("--gap").unwrap();
        assert_eq!(gap.syntax, PropertySyntax::Length);
        assert!(gap.inherits);
        assert_eq!(gap.initial_value.as_deref(), Some("0px"));
        let op = registry.get("--op").unwrap();
        assert_eq!(op.syntax, PropertySyntax::Universal);
        assert!(!op.inherits);
        let ok = |syntax, value| PropertyRegistry::validate_value(syntax, value, &limits);
        assert!(ok(PropertySyntax::Length, "12px"));
        assert!(!ok(PropertySyntax::Length, "50%"));
        assert!(ok(PropertySyntax::Color, "#fff"));
        assert!(ok(PropertySyntax::Angle, "45deg"));
        assert!(ok(PropertySyntax::CustomIdent, "ease-in"));
        assert!(!ok(PropertySyntax::Integer, "1.5"));
        assert!(ok(PropertySyntax::Number, "-2.5"));
        assert!(ok(PropertySyntax::Percentage, "25%"));
        assert!(ok(PropertySyntax::LengthPercentage, "calc(10px + 5%)"));
        let mut custom = PropertyRegistry::default();
        custom.register(PropertyRegistration {
            name: "--x".into(),
            syntax: PropertySyntax::Universal,
            inherits: false,
            initial_value: None,
        });
        assert!(custom.get("--x").is_some());
        let sheet = parse_stylesheet(src, &limits);
        let mut from_sheet = PropertyRegistry::default();
        assert!(from_sheet.is_empty());
        from_sheet.register_from_stylesheet(src, &sheet);
        assert_eq!(from_sheet.iter().count(), 2);
        assert!(from_sheet.get("--gap").is_some());
    }

    #[test]
    fn registers_many_properties_with_last_wins_and_trimmed_lookup() {
        let mut registry = PropertyRegistry::default();
        for i in 0..2_000 {
            registry.register(PropertyRegistration {
                name: format!("--p{i}"),
                syntax: PropertySyntax::Number,
                inherits: false,
                initial_value: None,
            });
        }
        assert_eq!(registry.iter().count(), 2_000);
        registry.register(PropertyRegistration {
            name: "--p0".into(),
            syntax: PropertySyntax::Color,
            inherits: true,
            initial_value: Some("#fff".into()),
        });
        assert_eq!(registry.iter().count(), 2_000);
        assert_eq!(registry.iter().next().unwrap().name, "--p0");
        let first = registry.get("  --p0  ").unwrap();
        assert_eq!(first.syntax, PropertySyntax::Color);
        assert!(first.inherits);
        assert_eq!(first.initial_value.as_deref(), Some("#fff"));
        assert!(registry.get("--p1999").is_some());
        assert!(registry.get("--missing").is_none());
    }
}
