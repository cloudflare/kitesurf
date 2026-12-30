// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sand versions of the page-wide at-rule helpers and `@counter-style` lookups. The sheet tree
//! and the cascade order come from the one `RuleIndex` that `SandSheets` owns.

use std::sync::Arc;

use sand::at_rules::counter_style::CounterStyle;
use sand::at_rules::font_face::FontFace;
use sand::cascade::at_rule_index::AtRuleValue;
use sand::cssom::animation::KeyframesRule;
use sand::dom::MediaEnv;
use sand::limits::StyleLimits;
use sand::syntax::{parse_stylesheet, Rule};

use crate::{Document, NodeId};

use super::{SandSheets, SheetKey, SheetSpec, SheetTree};

/// Whether a parsed rule list has an `@counter-style`, `@font-face` or `@property` rule at any
/// depth. Sand keeps at-rules by name, so an invalid one still counts.
pub(crate) fn has_page_wide_rules(rules: &[Rule], src: &str) -> bool {
    rules.iter().any(|rule| match rule {
        Rule::At(at) => {
            let name = at.name_span.slice(src).trim_start_matches('@');
            is_page_wide_at(name) || has_page_wide_rules(&at.nested_rules, src)
        }
        Rule::Style(style) => has_page_wide_rules(&style.nested_rules, src),
    })
}

fn is_page_wide_at(name: &str) -> bool {
    ["counter-style", "font-face", "property"]
        .iter()
        .any(|kept| name.eq_ignore_ascii_case(kept))
}

fn css_has_page_wide_rules(css: &str) -> bool {
    let parsed = parse_stylesheet(css, &StyleLimits::default());
    has_page_wide_rules(&parsed.rules, css)
}

/// The media attribute list that Sand keeps: its text, parsed again when it is evaluated.
/// An absent or blank list is empty and always matches.
pub fn parse_media_list_for(media: Option<&str>) -> Option<String> {
    media
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
}

fn tree_node(doc: &Document, tree: SheetTree) -> NodeId {
    match tree {
        SheetTree::Document => doc.root(),
        SheetTree::Shadow(node) => doc.attached_shadow_root_id(node).unwrap_or(node),
    }
}

fn scope_tree(doc: &Document, scope: NodeId) -> NodeId {
    if scope == doc.root() || doc.shadow_root_data(scope).is_some() {
        scope
    } else {
        doc.containing_shadow_root_id(scope).unwrap_or(doc.root())
    }
}

impl SandSheets {
    /// Whether the sheet `key` holds a page-wide at-rule anywhere in its text.
    pub fn sheet_has_page_wide_rules(&self, key: SheetKey) -> bool {
        self.index_of(key)
            .is_some_and(|idx| css_has_page_wide_rules(&self.entries[idx].css))
    }

    /// Whether any document or shadow sheet holds a page-wide at-rule.
    pub fn any_sheet_has_page_wide_rules(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| css_has_page_wide_rules(&entry.css))
    }

    /// The tree with the author rule that `name` means in `scope`: that tree itself, or the
    /// nearest one around its host that has a rule. `None` leaves the name to built-in styles.
    pub fn counter_style_tree(&self, doc: &Document, name: &str, scope: NodeId) -> Option<NodeId> {
        let mut tree = scope_tree(doc, scope);
        while self.counter_style_in(doc, name, tree).is_none() {
            let host = doc.shadow_root_data(tree)?.host;
            tree = doc.containing_shadow_root_id(host).unwrap_or(doc.root());
        }
        Some(tree)
    }

    /// The author rule for `name` in `tree` itself, which `counter_style_tree` finds.
    pub fn counter_style_rule(
        &self,
        doc: &Document,
        name: &str,
        tree: NodeId,
    ) -> Option<CounterStyle> {
        self.counter_style_in(doc, name, tree).cloned()
    }

    pub fn keyframes_rule(
        &self,
        doc: &Document,
        name: &str,
        scope: NodeId,
    ) -> Option<&KeyframesRule> {
        let mut tree = scope_tree(doc, scope);
        loop {
            let mut found = None;
            for rule in self.index.keyframes() {
                if self.sheet_tree_node(doc, rule.sheet_slot) != Some(tree) {
                    continue;
                }
                if let AtRuleValue::Keyframes(keyframes) = rule.value {
                    if keyframes.name == name {
                        found = Some(keyframes);
                    }
                }
            }
            if let Some(rule) = found {
                return Some(rule);
            }
            let host = doc.shadow_root_data(tree)?.host;
            tree = doc.containing_shadow_root_id(host).unwrap_or(doc.root());
        }
    }

    /// Collect every `@font-face` rule in effect in the document tree, in cascade order.
    pub fn collect_font_face_rules(&self) -> Vec<FontFace> {
        let mut faces = Vec::new();
        for rule in self.index.font_faces() {
            if self.sheet_tree(rule.sheet_slot) != Some(SheetTree::Document) {
                continue;
            }
            if let AtRuleValue::FontFace(face) = rule.value {
                faces.push(face.clone());
            }
        }
        faces
    }

    /// Add an empty sheet at `at` with the media text and disabled state of a deferred style.
    pub fn placeholder_media_sheet(
        &mut self,
        at: usize,
        owner: NodeId,
        media: Option<&str>,
        disabled: bool,
        env: &dyn MediaEnv,
    ) -> SheetKey {
        let spec = SheetSpec {
            css: Arc::from(""),
            owner: Some(owner),
            tree: SheetTree::Document,
            media,
            media_conditions: &[],
            layer: None,
            supports: None,
            import_parent: None,
            disabled,
            base: None,
        };
        self.insert_sheet(at, spec, env)
    }

    fn counter_style_in(&self, doc: &Document, name: &str, tree: NodeId) -> Option<&CounterStyle> {
        let mut found = None;
        for rule in self.index.counter_styles() {
            if self.sheet_tree_node(doc, rule.sheet_slot) != Some(tree) {
                continue;
            }
            if let AtRuleValue::CounterStyle(style) = rule.value {
                if style.name == name {
                    found = Some(style);
                }
            }
        }
        found
    }

    fn sheet_tree(&self, slot: u16) -> Option<SheetTree> {
        self.entries
            .iter()
            .find(|entry| entry.slot == Some(slot))
            .map(|entry| entry.tree)
    }

    fn sheet_tree_node(&self, doc: &Document, slot: u16) -> Option<NodeId> {
        Some(tree_node(doc, self.sheet_tree(slot)?))
    }
}

#[cfg(test)]
mod tests;
