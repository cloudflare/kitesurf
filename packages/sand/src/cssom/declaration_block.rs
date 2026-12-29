// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Mutable CSS declaration block backing element.style and rule style.

use std::fmt::Write;

use crate::cascade::apply::longhand_accepts;
use crate::limits::StyleLimits;
use crate::properties::ext::syntax::declaration_value;
use crate::properties::longhands_for;
use crate::properties::{
    expand_shorthand, lookup_property, lookup_shorthand, property_meta, PropertyId, ShorthandId,
};
use crate::syntax::fast_scan::is_valid_decl_name;
use crate::syntax::parse_declaration_list;
use crate::syntax::tokenizer::{normalize_value, unescape_css};
use crate::values::attr::validate_calls;

/// Canonical longhand id or a case-sensitive custom property name.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Name {
    Property(PropertyId),
    Custom(String),
}

impl Name {
    fn text(&self) -> &str {
        match self {
            Name::Property(property) => property_meta(*property).name(),
            Name::Custom(custom) => custom.as_str(),
        }
    }
}

/// One declaration: its name, trimmed value text and priority.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Declaration {
    name: Name,
    value: String,
    important: bool,
}

enum Target<'a> {
    Property(PropertyId),
    Shorthand(ShorthandId),
    Custom(&'a str),
}

fn resolve(name: &str) -> Option<Target<'_>> {
    if name.trim_ascii().len() != name.len() {
        return None;
    }
    if name.starts_with("--") {
        return is_valid_decl_name(name.as_bytes(), 0, name.len()).then_some(Target::Custom(name));
    }
    if name.starts_with('-') {
        return lookup_shorthand(name)
            .map(Target::Shorthand)
            .or_else(|| lookup_property(name).map(Target::Property));
    }
    lookup_property(name)
        .map(Target::Property)
        .or_else(|| lookup_shorthand(name).map(Target::Shorthand))
}

fn valid_longhand(property: PropertyId, value: &str, limits: &StyleLimits) -> bool {
    longhand_accepts(property, value, limits) && validate_calls(value)
}

/// An ordered CSS declaration block, as CSSOM exposes element.style and rule style.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DeclarationBlock {
    entries: Vec<Declaration>,
}

impl DeclarationBlock {
    /// Parse a declaration list, expanding shorthands and applying importance precedence.
    pub fn parse(css: &str, limits: &StyleLimits) -> Self {
        let mut block = Self::default();
        for raw in parse_declaration_list(css, limits) {
            let name = unescape_css(raw.name_span.slice(css));
            let value = raw.value_span.slice(css);
            block.apply_text(&name, value, raw.important, limits, true);
        }
        block
    }

    /// Number of declarations in the block.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the block has no declarations.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Property name at `index`, in insertion order.
    pub fn item(&self, index: usize) -> Option<&str> {
        self.entries.get(index).map(|decl| decl.name.text())
    }

    /// Value of a longhand or custom property.
    pub fn value(&self, name: &str) -> Option<&str> {
        if name.starts_with("--") {
            return self.find_custom(name).map(|decl| decl.value.as_str());
        }
        let property = lookup_property(name)?;
        self.find_property(property).map(|decl| decl.value.as_str())
    }

    /// Whether a longhand, custom property or shorthand is important.
    pub fn is_important(&self, name: &str) -> bool {
        match resolve(name) {
            Some(Target::Property(property)) => self
                .find_property(property)
                .is_some_and(|decl| decl.important),
            Some(Target::Custom(custom)) => {
                self.find_custom(custom).is_some_and(|decl| decl.important)
            }
            Some(Target::Shorthand(shorthand)) => {
                let longhands = longhands_for(shorthand);
                !longhands.is_empty()
                    && longhands
                        .iter()
                        .all(|&property| self.find_property(property).is_some_and(|d| d.important))
            }
            None => false,
        }
    }

    /// Set one property or shorthand; false when the name or value is invalid.
    /// An empty value removes the property, as in `setProperty`.
    pub fn set(&mut self, name: &str, value: &str, important: bool, limits: &StyleLimits) -> bool {
        let is_blank = value.trim_ascii().is_empty();
        if value.is_empty() || (is_blank && !name.starts_with("--")) {
            return self.remove(name);
        }
        self.apply_text(name, value, important, limits, false)
    }

    /// Remove a property, custom property or shorthand's longhands; false when nothing matched.
    pub fn remove(&mut self, name: &str) -> bool {
        let target = resolve(name);
        if target.is_none() {
            return false;
        }
        let before = self.entries.len();
        self.entries.retain(|decl| match (&target, &decl.name) {
            (Some(Target::Property(property)), Name::Property(stored)) => stored != property,
            (Some(Target::Custom(custom)), Name::Custom(stored)) => stored.as_str() != *custom,
            (Some(Target::Shorthand(shorthand)), Name::Property(stored)) => {
                !longhands_for(*shorthand).contains(stored)
            }
            _ => true,
        });
        self.entries.len() != before
    }

    /// Serialize the block as CSS declaration-list text.
    pub fn css_text(&self) -> String {
        let mut out = String::new();
        for decl in &self.entries {
            if !out.is_empty() {
                out.push(' ');
            }
            let priority = if decl.important { " !important" } else { "" };
            let _ = write!(out, "{}: {}{};", decl.name.text(), decl.value, priority);
        }
        out
    }

    fn find_property(&self, property: PropertyId) -> Option<&Declaration> {
        self.entries
            .iter()
            .find(|decl| decl.name == Name::Property(property))
    }

    fn find_custom(&self, custom: &str) -> Option<&Declaration> {
        self.entries.iter().find(|decl| match &decl.name {
            Name::Custom(stored) => stored == custom,
            Name::Property(_) => false,
        })
    }

    fn apply_text(
        &mut self,
        name: &str,
        raw_value: &str,
        important: bool,
        limits: &StyleLimits,
        from_parse: bool,
    ) -> bool {
        let trimmed = raw_value.trim_ascii();
        if name.starts_with("--") {
            return self.apply_value(name, trimmed, important, limits, from_parse);
        }
        let normalized = normalize_value(trimmed);
        self.apply_value(name, normalized.trim_ascii(), important, limits, from_parse)
    }

    fn apply_value(
        &mut self,
        name: &str,
        value: &str,
        important: bool,
        limits: &StyleLimits,
        from_parse: bool,
    ) -> bool {
        let Some(target) = resolve(name) else {
            return false;
        };
        match target {
            Target::Custom(custom) => {
                let Some(text) = declaration_value(value, limits) else {
                    return false;
                };
                let name = Name::Custom(custom.to_string());
                self.store(name, text.into_owned(), important, from_parse);
                true
            }
            Target::Property(property) => {
                if !valid_longhand(property, value, limits) {
                    return false;
                }
                self.store(
                    Name::Property(property),
                    value.to_string(),
                    important,
                    from_parse,
                );
                true
            }
            Target::Shorthand(shorthand) => {
                self.apply_shorthand(shorthand, value, important, limits, from_parse)
            }
        }
    }

    fn apply_shorthand(
        &mut self,
        shorthand: ShorthandId,
        value: &str,
        important: bool,
        limits: &StyleLimits,
        from_parse: bool,
    ) -> bool {
        let Some(expanded) = expand_shorthand(shorthand, value, limits) else {
            return false;
        };
        let valid = !expanded.is_empty()
            && expanded.iter().all(|decl| {
                !decl.value.is_empty() && valid_longhand(decl.property, &decl.value, limits)
            });
        if !valid {
            return false;
        }
        for decl in expanded {
            let name = Name::Property(decl.property);
            self.store(name, decl.value, important, from_parse);
        }
        true
    }

    /// Chrome moves a repeated declaration to the end while it parses. A set keeps the place of
    /// the old value, unless that one was important.
    fn store(&mut self, name: Name, value: String, important: bool, from_parse: bool) {
        let mut decl = Declaration {
            name,
            value,
            important,
        };
        if let Some(at) = self.entries.iter().position(|old| old.name == decl.name) {
            let old = &mut self.entries[at];
            if !from_parse && !old.important {
                *old = decl;
                return;
            }
            let old = self.entries.remove(at);
            if from_parse && old.important && !decl.important {
                decl = old;
            }
        }
        self.entries.push(decl);
    }
}

#[cfg(test)]
mod tests {
    use super::DeclarationBlock;
    use crate::limits::StyleLimits;

    fn limits() -> StyleLimits {
        StyleLimits::default()
    }

    #[test]
    fn parses_and_expands_shorthands() {
        let block = DeclarationBlock::parse("color: red; margin: 1px 2px", &limits());
        assert_eq!(block.len(), 5);
        assert_eq!(block.item(0), Some("color"));
        assert_eq!(block.value("margin-left"), Some("2px"));
    }

    #[test]
    fn set_validates_and_updates_in_place() {
        let limits = limits();
        let mut block = DeclarationBlock::parse("color: red; margin: 1px 2px", &limits);
        assert!(!block.set("color", "notacolor", false, &limits));
        assert_eq!(block.value("color"), Some("red"));
        assert!(block.set("color", "blue", true, &limits));
        assert!(block.is_important("color"));
        assert!(block.remove("margin"));
        assert_eq!(block.len(), 1);
        assert!(block.set("COLOR", "green", false, &limits));
        assert_eq!(block.value("color"), Some("green"));
        assert!(!block.set("not-a-property", "1px", false, &limits));
    }

    #[test]
    fn declarations_keep_the_order_chrome_159_gives_them() {
        let limits = limits();
        let parsed = |css: &str| DeclarationBlock::parse(css, &limits).css_text();
        assert_eq!(
            parsed("color:red;width:1px;color:blue"),
            "width: 1px; color: blue;"
        );
        assert_eq!(
            parsed("color:red!important;width:1px;color:blue"),
            "width: 1px; color: red !important;"
        );
        assert_eq!(parsed("--x:;col\\6fr:red"), "--x: ; color: red;");
        let set = |css: &str, name: &str, value: &str| {
            let mut block = DeclarationBlock::parse(css, &limits);
            block.set(name, value, false, &limits);
            block.css_text()
        };
        assert_eq!(
            set("color:red;width:1px", "color", "blue"),
            "color: blue; width: 1px;"
        );
        assert_eq!(
            set("color:red!important;width:1px", "color", "blue"),
            "width: 1px; color: blue;"
        );
        assert_eq!(set("color:red;width:1px", "color", ""), "width: 1px;");
        assert_eq!(set("--x:1", "--x", ""), "");
        assert_eq!(set("--x:1", "--x", " "), "--x: ;");
        assert_eq!(set("color:red", " color ", "blue"), "color: red;");
        assert_eq!(set("color:red", "co\\6cor", "blue"), "color: red;");
        assert_eq!(set("color:red", "color", "blue !important"), "color: red;");
    }

    #[test]
    fn parse_keeps_earlier_important() {
        let block = DeclarationBlock::parse("color: red !important; color: blue", &limits());
        assert_eq!(block.value("color"), Some("red"));
        assert!(block.is_important("color"));
    }

    #[test]
    fn custom_names_are_case_sensitive() {
        let block = DeclarationBlock::parse("--A: x; --a: y", &limits());
        assert_eq!(block.len(), 2);
        assert_eq!(block.value("--A"), Some("x"));
        assert_eq!(block.value("--a"), Some("y"));
    }

    #[test]
    fn css_text_is_canonical() {
        let block = DeclarationBlock::parse("color:red!important;--x: 1", &limits());
        assert_eq!(block.css_text(), "color: red !important; --x: 1;");
    }
}
