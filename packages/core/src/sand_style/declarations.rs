// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sand twins of the CSSOM declaration helpers in `style/cssom.rs` and `style/inline_style.rs`:
//! the `style` attribute, rule declaration blocks and `@font-face` descriptor blocks.

use std::borrow::Cow;

use sand::at_rules::descriptors::{DescriptorBlock, DescriptorKind};
use sand::at_rules::font_face;
use sand::cssom::DeclarationBlock;
use sand::limits::StyleLimits;
use sand::properties::{lookup_property, lookup_shorthand, PropertyId};

/// The kinds of rule that know a property name, as bits; the shim has the same values.
pub const IN_STYLE_RULE: u32 = 1;
pub const IN_PAGE_RULE: u32 = 2;
pub const IN_FONT_FACE_RULE: u32 = 4;

/// One declaration as `ks_parse_inline_style` lists it for the page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InlineProp {
    pub name: String,
    pub value: String,
    pub important: bool,
}

/// Which at-rule's declaration block a store holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuleKind {
    Style,
    Keyframe,
    Page,
}

/// Whether a property may appear in a `@page` declaration block; `transform` may not.
pub fn page_property_allowed(id: PropertyId) -> bool {
    id != PropertyId::Transform
}

/// Whether a property name is known in a rule kind, twin of `property_allowed_in_rule`.
pub fn property_allowed_in_rule(rule: RuleKind, name: &str) -> bool {
    rule != RuleKind::Page
        || !name.trim_ascii().eq_ignore_ascii_case("transform")
        || lookup_property(name).is_none_or(page_property_allowed)
}

/// A declaration block of a rule, with what that rule does not allow dropped.
pub fn parse_style_block(css: &str, rule: RuleKind, limits: &StyleLimits) -> DeclarationBlock {
    let mut block = DeclarationBlock::parse(css, limits);
    if rule == RuleKind::Page {
        block.remove("transform");
    }
    block
}

/// The value of a property, shorthand or custom property, as `element.style` returns it.
pub fn value_of(block: &DeclarationBlock, name: &str) -> String {
    block.value(name).map(Cow::into_owned).unwrap_or_default()
}

/// `block` with `name` set to `value`, or nothing when the value is invalid or changes nothing.
pub fn with_property(
    block: &DeclarationBlock,
    name: &str,
    value: &str,
    important: bool,
    limits: &StyleLimits,
) -> Option<DeclarationBlock> {
    let mut changed = block.clone();
    if !changed.set(name, value, important, limits) || changed.css_text() == block.css_text() {
        return None;
    }
    Some(changed)
}

/// `block` without the property `name`, or nothing if it is not there.
pub fn without_property(block: &DeclarationBlock, name: &str) -> Option<DeclarationBlock> {
    let mut changed = block.clone();
    changed.remove(name).then_some(changed)
}

/// Which style objects know `name`: a style rule, a page rule or a `@font-face` descriptor.
pub fn style_name_kinds(name: &str) -> u32 {
    let mut kinds = 0;
    let exact = name.trim_ascii() == name;
    if exact && (lookup_property(name).is_some() || lookup_shorthand(name).is_some()) {
        kinds |= IN_STYLE_RULE;
        if property_allowed_in_rule(RuleKind::Page, name) {
            kinds |= IN_PAGE_RULE;
        }
    }
    if exact && (name.eq_ignore_ascii_case("size") || name.eq_ignore_ascii_case("page-orientation"))
    {
        kinds |= IN_PAGE_RULE;
    }
    if font_face::descriptor_name(name).is_some() {
        kinds |= IN_FONT_FACE_RULE;
    }
    kinds
}

/// The declarations of a `style` attribute text, twin of `ks_parse_inline_style`.
pub fn inline_style_props(css: &str, limits: &StyleLimits) -> Vec<InlineProp> {
    let block = DeclarationBlock::parse(css, limits);
    (0..block.len())
        .filter_map(|index| {
            let name = block.item(index)?;
            Some(InlineProp {
                name: name.to_owned(),
                value: block.value(name)?.into_owned(),
                important: block.is_important(name),
            })
        })
        .collect()
}

/// The `@font-face` descriptors of a rule's declaration text.
pub fn parse_font_face_descriptors(css: &str) -> DescriptorBlock {
    DescriptorBlock::parse(DescriptorKind::FontFace, css)
}

/// The descriptor names of a `@font-face` text, in order, each once.
pub fn font_face_descriptor_names(css: &str) -> Vec<String> {
    let block = parse_font_face_descriptors(css);
    (0..block.len())
        .filter_map(|index| block.item(index).map(str::to_owned))
        .collect()
}

#[derive(Clone, Debug)]
enum Backing {
    Properties(DeclarationBlock),
    FontFace(DescriptorBlock),
}

/// Twin of `RuleStyleDeclarationStore`: a rule's declarations as CSSOM mutates them, the text the
/// cascade reads and the declaration names it lists.
#[derive(Clone, Debug)]
pub struct DeclarationStore {
    backing: Backing,
    rule: RuleKind,
    cascade_text: String,
    names: Vec<String>,
    limits: StyleLimits,
}

impl DeclarationStore {
    /// A store over `context`'s declaration text: "style", "keyframe", "page" or "font-face".
    pub fn new(context: &str, css_text: &str, limits: StyleLimits) -> Option<Self> {
        let rule = match context {
            "style" => RuleKind::Style,
            "keyframe" => RuleKind::Keyframe,
            "page" => RuleKind::Page,
            "font-face" => RuleKind::Style,
            _ => return None,
        };
        let backing = if context == "font-face" {
            Backing::FontFace(parse_font_face_descriptors(css_text))
        } else {
            Backing::Properties(parse_style_block(css_text, rule, &limits))
        };
        let mut store = Self {
            backing,
            rule,
            cascade_text: css_text.to_owned(),
            names: Vec::new(),
            limits,
        };
        store.refresh_names(css_text);
        Some(store)
    }

    /// The canonical text of the declarations.
    pub fn css_text(&self) -> String {
        match &self.backing {
            Backing::Properties(block) => block.css_text(),
            Backing::FontFace(block) => block.css_text(),
        }
    }

    /// The text the cascade reads: the supplied text until a mutation canonicalizes it.
    pub fn cascade_text(&self) -> String {
        self.cascade_text.clone()
    }

    /// The value of one declaration.
    pub fn get_property_value(&self, name: &str) -> String {
        match &self.backing {
            Backing::Properties(block) => value_of(block, name),
            Backing::FontFace(block) => block.value(name).unwrap_or_default().to_owned(),
        }
    }

    /// "important" for a declaration set as important, else nothing.
    pub fn get_property_priority(&self, name: &str) -> String {
        let Backing::Properties(block) = &self.backing else {
            return String::new();
        };
        if block.is_important(name) {
            "important".to_owned()
        } else {
            String::new()
        }
    }

    /// Set one declaration; false when the name, value or priority is invalid or changes nothing.
    pub fn set_property(&mut self, name: &str, value: &str, priority: &str) -> bool {
        if value.is_empty() {
            let had = self.has_property(name);
            self.remove_property(name);
            return had;
        }
        let important = match priority {
            "" => false,
            _ if priority.eq_ignore_ascii_case("important") => true,
            _ => return false,
        };
        let changed = match &mut self.backing {
            Backing::Properties(block) => {
                if self.rule == RuleKind::Keyframe && important {
                    return false;
                }
                if !property_allowed_in_rule(self.rule, name) {
                    return false;
                }
                let before = block.css_text();
                if !block.set(name, value, important, &self.limits) || block.css_text() == before {
                    return false;
                }
                true
            }
            Backing::FontFace(block) => {
                if !priority.is_empty() || !block.set(name, value) {
                    return false;
                }
                if let Some(canonical) = font_face::descriptor_name(name) {
                    if !self.names.iter().any(|known| known == canonical) {
                        self.names.push(canonical.to_owned());
                    }
                }
                true
            }
        };
        if changed {
            self.commit_mutation();
        }
        changed
    }

    /// Whether a declaration for `name` is present.
    pub fn has_property(&self, name: &str) -> bool {
        match &self.backing {
            Backing::Properties(block) => block.contains(name),
            Backing::FontFace(block) => block.value(name).is_some(),
        }
    }

    /// Remove one declaration and return the value it had, or nothing when it was absent.
    pub fn remove_property(&mut self, name: &str) -> String {
        let old = match lookup_shorthand(name) {
            Some(_) => String::new(),
            None => self.get_property_value(name),
        };
        let removed = match &mut self.backing {
            Backing::Properties(block) => block.remove(name),
            Backing::FontFace(block) => block.remove(name),
        };
        if !removed {
            return String::new();
        }
        if let Backing::FontFace(_) = &self.backing {
            self.names
                .retain(|candidate| !candidate.eq_ignore_ascii_case(name));
        }
        self.commit_mutation();
        old
    }

    /// The number of declarations in the block.
    pub fn length(&self) -> u32 {
        u32::try_from(self.names.len()).unwrap_or(u32::MAX)
    }

    /// The declaration name at `index`, or an empty string past the end.
    pub fn item(&self, index: u32) -> &str {
        self.names.get(index as usize).map_or("", String::as_str)
    }

    /// Replace all declarations with `css_text`, keeping the text the cascade reads.
    pub fn set_css_text(&mut self, css_text: &str) {
        self.backing = match &self.backing {
            Backing::Properties(_) => {
                Backing::Properties(parse_style_block(css_text, self.rule, &self.limits))
            }
            Backing::FontFace(_) => Backing::FontFace(parse_font_face_descriptors(css_text)),
        };
        self.cascade_text = css_text.to_owned();
        self.refresh_names(css_text);
    }

    fn refresh_names(&mut self, source_text: &str) {
        self.names = match &self.backing {
            Backing::Properties(block) => (0..block.len())
                .filter_map(|index| block.item(index).map(str::to_owned))
                .collect(),
            Backing::FontFace(_) => font_face_descriptor_names(source_text),
        };
    }

    fn commit_mutation(&mut self) {
        // Property-level mutations canonicalize cascade text; cssText preserves supplied text.
        self.cascade_text = self.css_text();
        if let Backing::Properties(block) = &self.backing {
            self.names = (0..block.len())
                .filter_map(|index| block.item(index).map(str::to_owned))
                .collect();
        }
    }
}

#[cfg(test)]
mod tests;
