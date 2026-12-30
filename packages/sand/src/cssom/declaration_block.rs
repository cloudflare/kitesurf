// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Mutable CSS declaration block backing element.style and rule style.

use std::borrow::Cow;
use std::fmt::Write;

use crate::cascade::apply::longhand_accepts;
use crate::limits::StyleLimits;
use crate::properties::ext::syntax::declaration_value;
use crate::properties::longhands_for;
use crate::properties::{
    expand_shorthand, lookup_property, lookup_shorthand, parse_css_wide, property_meta,
    shorthand_name, PropertyId, ShorthandId,
};
use crate::syntax::fast_scan::is_valid_decl_name;
use crate::syntax::parse_declaration_list;
use crate::syntax::tokenizer::{normalize_value, unescape_css};
use crate::values::attr::validate_calls;

use super::shorthand_text::{shorthand_text, SUPPORTED_SHORTHANDS};
use super::specified_text::{has_var, specified_text};

/// Canonical longhand id or a case-sensitive custom property name.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Name {
    Property(PropertyId),
    Custom(String),
}

impl Name {
    fn text(&self) -> &str {
        match self {
            Name::Property(PropertyId::FontWidth) => "font-stretch",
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
    pending: bool,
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

    /// Value of a longhand, custom property or serializable shorthand.
    pub fn value(&self, name: &str) -> Option<Cow<'_, str>> {
        if name.starts_with("--") {
            return self
                .find_custom(name)
                .map(|decl| Cow::Borrowed(decl.value.as_str()));
        }
        if let Some(property) = lookup_property(name) {
            return self.find_property(property).map(|decl| {
                if decl.pending {
                    Cow::Borrowed("")
                } else {
                    Cow::Borrowed(decl.value.as_str())
                }
            });
        }
        self.shorthand_value(lookup_shorthand(name)?)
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

    /// Set one property or shorthand; true only when the block changed.
    /// An empty value removes the property, as in `setProperty`.
    pub fn set(&mut self, name: &str, value: &str, important: bool, limits: &StyleLimits) -> bool {
        if value.is_empty() {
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

    /// Whether a longhand, custom property or any longhand of a shorthand is present.
    pub fn contains(&self, name: &str) -> bool {
        match resolve(name) {
            Some(Target::Property(property)) => self.find_property(property).is_some(),
            Some(Target::Custom(custom)) => self.find_custom(custom).is_some(),
            Some(Target::Shorthand(shorthand)) => longhands_for(shorthand)
                .iter()
                .any(|&property| self.find_property(property).is_some()),
            None => false,
        }
    }

    /// Serialize the block as CSS declaration-list text.
    pub fn css_text(&self) -> String {
        let mut out = String::new();
        let mut covered: Vec<PropertyId> = Vec::new();
        for decl in &self.entries {
            let property = match &decl.name {
                Name::Property(property) => *property,
                Name::Custom(_) => {
                    write_entry(&mut out, decl.name.text(), &decl.value, decl.important);
                    continue;
                }
            };
            if covered.contains(&property) {
                continue;
            }
            if let Some((shorthand, text)) = self.shorthand_at(property) {
                covered.extend_from_slice(longhands_for(shorthand));
                write_entry(&mut out, shorthand_name(shorthand), &text, decl.important);
                continue;
            }
            let value = if decl.pending {
                ""
            } else {
                decl.value.as_str()
            };
            write_entry(&mut out, decl.name.text(), value, decl.important);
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

    fn shorthand_value(&self, shorthand: ShorthandId) -> Option<Cow<'_, str>> {
        let longhands = longhands_for(shorthand);
        let first = self.find_property(*longhands.first()?)?;
        let important = first.important;
        let mut pending = 0usize;
        let mut values = Vec::with_capacity(longhands.len());
        for &property in longhands {
            let decl = self.find_property(property)?;
            if decl.important != important {
                return None;
            }
            pending += usize::from(decl.pending);
            values.push(decl.value.as_str());
        }
        if pending != 0 && pending != longhands.len() {
            return None;
        }
        shorthand_text(shorthand, &values).map(Cow::Owned)
    }

    fn shorthand_at(&self, property: PropertyId) -> Option<(ShorthandId, String)> {
        for &shorthand in SUPPORTED_SHORTHANDS {
            if !longhands_for(shorthand).contains(&property) {
                continue;
            }
            if let Some(text) = self.shorthand_value(shorthand) {
                return Some((shorthand, text.into_owned()));
            }
        }
        None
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
                self.store(name, text.into_owned(), important, from_parse, false)
            }
            Target::Property(property) => {
                if !valid_longhand(property, value, limits) {
                    return false;
                }
                let text = specified_text(property, value, limits);
                self.store(Name::Property(property), text, important, from_parse, false)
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
        let pending = has_var(value, limits);
        let Some(mut expanded) = expand_shorthand(shorthand, value, limits) else {
            return false;
        };
        let valid = !expanded.is_empty()
            && expanded.iter().all(|decl| {
                !decl.value.is_empty() && valid_longhand(decl.property, &decl.value, limits)
            });
        if !valid {
            return false;
        }
        let order = longhands_for(shorthand);
        expanded.sort_by_key(|decl| {
            order
                .iter()
                .position(|&property| property == decl.property)
                .unwrap_or(usize::MAX)
        });
        if shorthand == ShorthandId::Font && parse_css_wide(value).is_some() {
            const WIDE_ORDER: [PropertyId; 19] = [
                PropertyId::FontStyle,
                PropertyId::FontVariantLigatures,
                PropertyId::FontVariantCaps,
                PropertyId::FontVariantNumeric,
                PropertyId::FontVariantEastAsian,
                PropertyId::FontVariantAlternates,
                PropertyId::FontVariantPosition,
                PropertyId::FontVariantEmoji,
                PropertyId::FontWeight,
                PropertyId::FontWidth,
                PropertyId::FontSize,
                PropertyId::LineHeight,
                PropertyId::FontFamily,
                PropertyId::FontOpticalSizing,
                PropertyId::FontSizeAdjust,
                PropertyId::FontKerning,
                PropertyId::FontFeatureSettings,
                PropertyId::FontVariationSettings,
                PropertyId::FontLanguageOverride,
            ];
            expanded.sort_by_key(|decl| {
                WIDE_ORDER
                    .iter()
                    .position(|&property| property == decl.property)
                    .unwrap_or(usize::MAX)
            });
        }
        let mut changed = false;
        for decl in expanded {
            let name = Name::Property(decl.property);
            let text = specified_text(decl.property, &decl.value, limits);
            changed |= self.store(name, text, important, from_parse, pending);
        }
        changed
    }

    /// Chrome moves a repeated declaration to the end while it parses. A set keeps the place of
    /// the old value, unless that one was important. Returns whether the block changed.
    fn store(
        &mut self,
        name: Name,
        value: String,
        important: bool,
        from_parse: bool,
        pending: bool,
    ) -> bool {
        let mut decl = Declaration {
            name,
            value,
            important,
            pending,
        };
        if let Some(at) = self.entries.iter().position(|old| old.name == decl.name) {
            let old = &self.entries[at];
            if !from_parse && old.value == decl.value && old.important == decl.important {
                return false;
            }
            if !from_parse && !old.important {
                self.entries[at] = decl;
                return true;
            }
            let old = self.entries.remove(at);
            if from_parse && old.important && !decl.important {
                decl = old;
            }
        }
        self.entries.push(decl);
        true
    }
}

fn write_entry(out: &mut String, name: &str, value: &str, important: bool) {
    if !out.is_empty() {
        out.push(' ');
    }
    let priority = if important { " !important" } else { "" };
    let _ = write!(out, "{name}: {value}{priority};");
}

#[cfg(test)]
mod tests;
