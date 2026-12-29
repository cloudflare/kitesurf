// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Editable descriptor blocks for `@font-face` and `@counter-style` rules.

use crate::at_rules::{counter_style, font_face};
use crate::limits::StyleLimits;
use crate::syntax::{parse_declaration_list, unescape_css};

/// Which at-rule's descriptors a block holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DescriptorKind {
    FontFace,
    CounterStyle,
}

impl DescriptorKind {
    fn canonical(self, name: &str) -> Option<&'static str> {
        match self {
            DescriptorKind::FontFace => font_face::descriptor_name(name),
            DescriptorKind::CounterStyle => counter_style::descriptor_name(name),
        }
    }

    fn css(self, name: &str, value: &str) -> Option<String> {
        match self {
            DescriptorKind::FontFace => font_face::descriptor_css(name, value),
            DescriptorKind::CounterStyle => counter_style::descriptor_css(name, value),
        }
    }

    fn order(self, name: &str) -> usize {
        match self {
            DescriptorKind::FontFace => 0,
            DescriptorKind::CounterStyle => counter_style::descriptor_order(name),
        }
    }

    fn validates_after_set(self, name: &str) -> bool {
        match self {
            DescriptorKind::FontFace => false,
            DescriptorKind::CounterStyle => counter_style::decides_validity(name),
        }
    }

    fn valid(self, entries: &[Entry]) -> bool {
        match self {
            DescriptorKind::FontFace => true,
            DescriptorKind::CounterStyle => {
                counter_style::parse("a", &entries_css(entries)).is_some()
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Entry {
    name: &'static str,
    value: String,
}

/// An editable descriptor block, as CSSOM exposes a rule's style.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DescriptorBlock {
    kind: DescriptorKind,
    entries: Vec<Entry>,
}

impl DescriptorBlock {
    /// Parse a declaration block, dropping invalid descriptors.
    pub fn parse(kind: DescriptorKind, css: &str) -> Self {
        let limits = StyleLimits::default();
        let mut block = Self {
            kind,
            entries: Vec::new(),
        };
        for decl in parse_declaration_list(css, &limits) {
            if decl.important {
                continue;
            }
            let raw_name = unescape_css(decl.name_span.slice(css)).to_ascii_lowercase();
            let raw_value = decl.value_span.slice(css);
            let Some((name, value)) = block.descriptor(&raw_name, raw_value) else {
                continue;
            };
            store_entry(&mut block.entries, name, value, kind, true);
        }
        block
    }

    /// Which kind of descriptor block this is.
    pub fn kind(&self) -> DescriptorKind {
        self.kind
    }

    /// Number of descriptors in the block.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the block has no descriptors.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Descriptor name at `index`, in serialization order.
    pub fn item(&self, index: usize) -> Option<&str> {
        self.entries.get(index).map(|entry| entry.name)
    }

    /// Canonical value of a descriptor.
    pub fn value(&self, name: &str) -> Option<&str> {
        let name = self.kind.canonical(name)?;
        self.entries
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| entry.value.as_str())
    }

    /// Set one descriptor; an invalid value leaves the block unchanged.
    pub fn set(&mut self, name: &str, value: &str) -> bool {
        let Some((name, css)) = self.descriptor(name, value) else {
            return false;
        };
        if self.kind.validates_after_set(name) {
            let mut candidate = self.entries.clone();
            store_entry(&mut candidate, name, css, self.kind, false);
            if !self.kind.valid(&candidate) {
                return false;
            }
            self.entries = candidate;
            return true;
        }
        store_entry(&mut self.entries, name, css, self.kind, false);
        true
    }

    /// Remove a descriptor; false when the block has none.
    pub fn remove(&mut self, name: &str) -> bool {
        let Some(name) = self.kind.canonical(name) else {
            return false;
        };
        let before = self.entries.len();
        self.entries.retain(|entry| entry.name != name);
        self.entries.len() != before
    }

    /// Serialize the block as CSS declaration-list text.
    pub fn css_text(&self) -> String {
        entries_css(&self.entries)
    }

    fn descriptor(&self, name: &str, value: &str) -> Option<(&'static str, String)> {
        let name = self.kind.canonical(name)?;
        let value = self.kind.css(name, value)?;
        Some((name, value))
    }
}

fn entries_css(entries: &[Entry]) -> String {
    let mut out = String::new();
    for entry in entries {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(entry.name);
        out.push_str(": ");
        out.push_str(&entry.value);
        out.push(';');
    }
    out
}

fn store_entry(
    entries: &mut Vec<Entry>,
    name: &'static str,
    value: String,
    kind: DescriptorKind,
    from_parse: bool,
) {
    let existing = entries.iter().position(|entry| entry.name == name);
    match kind {
        DescriptorKind::FontFace => {
            if let Some(index) = existing {
                if from_parse {
                    entries.remove(index);
                    entries.push(Entry { name, value });
                } else {
                    entries[index].value = value;
                }
            } else {
                entries.push(Entry { name, value });
            }
        }
        DescriptorKind::CounterStyle => {
            if let Some(index) = existing {
                entries[index].value = value;
            } else {
                let order = kind.order(name);
                let at = entries.partition_point(|entry| kind.order(entry.name) < order);
                entries.insert(at, Entry { name, value });
            }
        }
    }
}

#[cfg(test)]
mod tests;
