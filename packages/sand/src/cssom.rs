// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Dynamic CSSStyleSheet, CSSStyleDeclaration, and CSSOM query helpers.

pub mod animation;
pub mod container;
pub mod property_reg;

pub use animation::{parse_keyframes, KeyframeStop, KeyframesRule};
pub use container::{eval_container_query, ContainerMetrics};
pub use property_reg::{PropertyRegistration, PropertyRegistry, PropertySyntax};

use crate::limits::StyleLimits;
use crate::properties::lookup_property;
use crate::syntax::tokenizer::with_tokens;
use crate::syntax::{parse_declaration_list, parse_stylesheet, Rule, Stylesheet};

/// Error returned by stylesheet mutation operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CssomError {
    IndexOutOfBounds,
    InvalidRule,
}

/// CSSStyleSheet with parsed rule text storage.
#[derive(Clone, Debug, Default)]
pub struct CssStyleSheet {
    pub disabled: bool,
    rules: Vec<String>,
}

impl CssStyleSheet {
    pub fn new(source: impl Into<String>) -> Self {
        let source = source.into();
        let rules = extract_rules(&source, &StyleLimits::default());
        Self {
            disabled: false,
            rules,
        }
    }

    pub fn replace_sync(&mut self, css: &str, limits: &StyleLimits) {
        self.rules = extract_rules(css, limits);
    }

    pub fn insert_rule(
        &mut self,
        rule_text: &str,
        index: usize,
        limits: &StyleLimits,
    ) -> Result<usize, CssomError> {
        if index > self.rules.len() {
            return Err(CssomError::IndexOutOfBounds);
        }
        let sheet = parse_stylesheet(rule_text, limits);
        if sheet.truncated || sheet.rules.len() != 1 {
            return Err(CssomError::InvalidRule);
        }
        let text = extract_rules_from_sheet(rule_text, &sheet)
            .pop()
            .ok_or(CssomError::InvalidRule)?;
        self.rules.insert(index, text);
        Ok(index)
    }

    pub fn delete_rule(&mut self, index: usize) -> Result<(), CssomError> {
        if index >= self.rules.len() {
            return Err(CssomError::IndexOutOfBounds);
        }
        self.rules.remove(index);
        Ok(())
    }

    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }

    pub fn rule_css_text(&self, index: usize) -> Option<&str> {
        self.rules.get(index).map(String::as_str)
    }

    pub fn to_css_text(&self) -> String {
        self.rules.join("\n")
    }
}

fn extract_rules(src: &str, limits: &StyleLimits) -> Vec<String> {
    let sheet = parse_stylesheet(src, limits);
    extract_rules_from_sheet(src, &sheet)
}

fn extract_rules_from_sheet(src: &str, sheet: &Stylesheet) -> Vec<String> {
    let starts: Vec<usize> = sheet.rules.iter().map(rule_start).collect();
    let mut rules = Vec::new();
    for (index, start) in starts.iter().enumerate() {
        let next = starts.get(index + 1).copied();
        let end = next.unwrap_or(src.len());
        let text = src.get(*start..end).unwrap_or("").trim();
        rules.extend((!text.is_empty()).then_some(text.to_owned()));
    }
    rules
}

fn rule_start(rule: &Rule) -> usize {
    match rule {
        Rule::Style(style) => style.selector_span.start as usize,
        Rule::At(at) => at.name_span.start as usize,
    }
}

/// CSSStyleDeclaration preserving declaration order and !important priority.
#[derive(Clone, Debug, Default)]
pub struct CssStyleDeclaration {
    entries: Vec<DeclarationEntry>,
}

#[derive(Clone, Debug)]
struct DeclarationEntry {
    name: String,
    value: String,
    important: bool,
}

impl CssStyleDeclaration {
    pub fn parse(css_text: &str, limits: &StyleLimits) -> Self {
        let mut out = Self::default();
        for decl in parse_declaration_list(css_text, limits) {
            let name = decl.name_span.slice(css_text).trim();
            let value = decl.value_span.slice(css_text).trim();
            let _ = out.set_property(name, value, decl.important, limits);
        }
        out
    }

    pub fn set_property(
        &mut self,
        name: &str,
        value: &str,
        important: bool,
        limits: &StyleLimits,
    ) -> bool {
        let canonical = canonical_name(name);
        let value = value.trim();
        if !valid_declaration(&canonical, value, limits) {
            return false;
        }
        if let Some(entry) = self.entries.iter_mut().find(|e| e.name == canonical) {
            entry.value = value.to_owned();
            entry.important = important;
            return true;
        }
        self.entries.push(DeclarationEntry {
            name: canonical,
            value: value.to_owned(),
            important,
        });
        true
    }

    pub fn remove_property(&mut self, name: &str) -> String {
        let canonical = canonical_name(name);
        let found = self.entries.iter().position(|e| e.name == canonical);
        found.map_or_else(String::new, |index| self.entries.remove(index).value)
    }

    pub fn get_property_value(&self, name: &str) -> String {
        let canonical = canonical_name(name);
        let found = self.entries.iter().find(|e| e.name == canonical);
        found.map_or_else(String::new, |e| e.value.clone())
    }

    pub fn get_property_priority(&self, name: &str) -> &'static str {
        let canonical = canonical_name(name);
        let found = self.entries.iter().find(|e| e.name == canonical);
        ["", "important"][usize::from(found.is_some_and(|e| e.important))]
    }

    pub fn css_text(&self) -> String {
        let mut out = String::new();
        for entry in &self.entries {
            out.push_str(&entry.name);
            out.push_str(": ");
            out.push_str(&entry.value);
            if entry.important {
                out.push_str(" !important");
            }
            out.push_str("; ");
        }
        out.trim_end().to_owned()
    }
}

fn canonical_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.starts_with("--") {
        trimmed.to_owned()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn valid_declaration(name: &str, value: &str, limits: &StyleLimits) -> bool {
    let valid_name = name != "--" && !value.is_empty() && lookup_property(name).is_some();
    with_tokens(value, limits, |tokens, truncated| {
        valid_name && !truncated && tokens.len() > 1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stylesheet_mutations() {
        let limits = StyleLimits::default();
        let mut sheet = CssStyleSheet::new("a { color: red; }");
        assert_eq!(sheet.rule_count(), 1);
        assert_eq!(sheet.rule_css_text(0), Some("a { color: red; }"));
        sheet.replace_sync(
            "@media screen { .b { width: 1px; } } .c { top: 0; }",
            &limits,
        );
        assert_eq!(sheet.rule_count(), 2);
        assert_eq!(sheet.insert_rule(".d { left: 2px; }", 1, &limits), Ok(1));
        assert_eq!(sheet.rule_css_text(1), Some(".d { left: 2px; }"));
        assert!(sheet.insert_rule("bad", 0, &limits).is_err());
        assert!(sheet
            .insert_rule(".x { color: blue; }", 99, &limits)
            .is_err());
        assert_eq!(sheet.delete_rule(1), Ok(()));
        assert_eq!(sheet.rule_count(), 2);
        assert!(sheet.delete_rule(5).is_err());
        assert!(sheet.to_css_text().contains(".c { top: 0; }"));
        assert_eq!(sheet.rule_css_text(9), None);
    }

    #[test]
    fn stylesheet_rule_text_roundtrip() {
        let limits = StyleLimits::default();
        let mut sheet = CssStyleSheet::new("a { color: red; } .b { top: 0; }");
        assert_eq!(sheet.rule_count(), 2);
        assert_eq!(sheet.insert_rule(".c { left: 1px; }", 2, &limits), Ok(2));
        assert_eq!(sheet.rule_css_text(2), Some(".c { left: 1px; }"));
        assert_eq!(
            sheet.to_css_text(),
            "a { color: red; }\n.b { top: 0; }\n.c { left: 1px; }"
        );
        let bad = sheet.insert_rule(".d { top: 1px; } .e { top: 2px; }", 0, &limits);
        assert_eq!(bad, Err(CssomError::InvalidRule));
        assert_eq!(sheet.rule_count(), 3);
        assert_eq!(sheet.delete_rule(2), Ok(()));
        assert_eq!(sheet.to_css_text(), "a { color: red; }\n.b { top: 0; }");
        assert_eq!(sheet.rule_css_text(2), None);
        assert_eq!(sheet.delete_rule(2), Err(CssomError::IndexOutOfBounds));
    }

    #[test]
    fn declaration_crud_and_serialization() {
        let limits = StyleLimits::default();
        let src = "color: red; width: 10px !important; unknown: x;";
        let mut decl = CssStyleDeclaration::parse(src, &limits);
        assert_eq!(decl.get_property_value("color"), "red");
        assert_eq!(decl.get_property_value("WIDTH"), "10px");
        assert_eq!(decl.get_property_priority("width"), "important");
        assert_eq!(decl.get_property_priority("color"), "");
        assert_eq!(decl.get_property_value("unknown"), "");
        assert!(decl.set_property("color", "blue", false, &limits));
        assert!(!decl.set_property("nope", "1px", false, &limits));
        assert!(decl.set_property("--x", "1", true, &limits));
        assert_eq!(decl.get_property_value("--x"), "1");
        assert_eq!(decl.remove_property("width"), "10px");
        assert_eq!(decl.remove_property("width"), "");
        assert_eq!(decl.css_text(), "color: blue; --x: 1 !important;");
    }
}
