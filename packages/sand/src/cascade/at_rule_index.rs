// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Collected `@page`, `@font-face`, `@counter-style` and `@keyframes` rules of active sheets.

use crate::at_rules::{counter_style, font_face, page};
use crate::cascade::rule_index::{Origin, RuleIndex};
use crate::cssom::KeyframesRule;
use crate::dom::NodeId;
use crate::limits::StyleLimits;
use crate::syntax::Span;

/// The at-rule kinds that the host reads from the active sheets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AtRuleKind {
    Page,
    FontFace,
    CounterStyle,
    Keyframes,
}

/// A parsed at-rule value.
#[derive(Clone, Debug, PartialEq)]
pub enum AtRuleValue {
    Page {
        selectors: page::PageSelectorList,
        rule: Option<page::PageRule>,
    },
    FontFace(font_face::FontFace),
    CounterStyle(counter_style::CounterStyle),
    Keyframes(KeyframesRule),
}

impl AtRuleValue {
    pub fn kind(&self) -> AtRuleKind {
        match self {
            Self::Page { .. } => AtRuleKind::Page,
            Self::FontFace(_) => AtRuleKind::FontFace,
            Self::CounterStyle(_) => AtRuleKind::CounterStyle,
            Self::Keyframes(_) => AtRuleKind::Keyframes,
        }
    }
}

/// Parse one at-rule kept during indexing. `name` has no leading `@` and `prelude` is trimmed.
pub fn parse_at_rule(
    name: &str,
    prelude: &str,
    block: Option<Span>,
    src: &str,
    limits: &StyleLimits,
) -> Option<AtRuleValue> {
    let body = block?.slice(src);
    if name.eq_ignore_ascii_case("page") {
        let selectors = page::PageSelectorList::parse(prelude)?;
        let rule = if selectors.selectors.len() <= 1 {
            page::PageRule::parse(prelude, body)
        } else {
            None
        };
        return Some(AtRuleValue::Page { selectors, rule });
    }
    if name.eq_ignore_ascii_case("font-face") {
        return font_face::FontFace::parse(body).map(AtRuleValue::FontFace);
    }
    if name.eq_ignore_ascii_case("counter-style") {
        return counter_style::parse(prelude, body).map(AtRuleValue::CounterStyle);
    }
    if name.eq_ignore_ascii_case("keyframes") {
        let text = format!("@keyframes {prelude} {{{body}}}");
        let parsed = crate::cssom::parse_keyframes(&text, limits)
            .into_iter()
            .next()?;
        return Some(AtRuleValue::Keyframes(parsed));
    }
    None
}

/// One at-rule stored on its sheet, with its cascade position.
#[derive(Clone, Debug, PartialEq)]
pub struct CollectedAtRule {
    pub sheet_slot: u16,
    pub owner: Option<NodeId>,
    pub origin: Origin,
    pub layer: u16,
    pub order: u32,
    pub value: AtRuleValue,
}

/// A read view of one collected at-rule with resolved cascade ranks.
#[derive(Clone, Copy, Debug)]
pub struct AtRuleRef<'a> {
    pub kind: AtRuleKind,
    pub sheet_slot: u16,
    pub owner: Option<NodeId>,
    pub origin: Origin,
    pub layer_rank: u16,
    pub sheet_rank: u32,
    pub value: &'a AtRuleValue,
}

/// Iterator over the collected at-rules of active sheets in cascade order.
pub struct AtRuleIter<'a> {
    index: &'a RuleIndex,
    items: std::vec::IntoIter<&'a CollectedAtRule>,
}

impl<'a> Iterator for AtRuleIter<'a> {
    type Item = AtRuleRef<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let rule = self.items.next()?;
        Some(AtRuleRef {
            kind: rule.value.kind(),
            sheet_slot: rule.sheet_slot,
            owner: rule.owner,
            origin: rule.origin,
            layer_rank: self.index.layer_rank(rule.layer),
            sheet_rank: self.index.sheet_rank(rule.sheet_slot),
            value: &rule.value,
        })
    }
}

impl RuleIndex {
    /// Every collected at-rule of the active sheets, in cascade order.
    pub fn at_rules(&self) -> AtRuleIter<'_> {
        let mut items: Vec<&CollectedAtRule> = Vec::new();
        for &slot in &self.sheet_order {
            if let Some(sheet) = self.sheets.get(slot as usize) {
                items.extend(sheet.at_rules.iter());
            }
        }
        items.sort_by_key(|rule| {
            (
                rule.origin,
                self.layer_rank(rule.layer),
                self.sheet_rank(rule.sheet_slot),
                rule.order,
            )
        });
        AtRuleIter {
            index: self,
            items: items.into_iter(),
        }
    }

    /// `@page` rules in cascade order.
    pub fn page_rules(&self) -> impl Iterator<Item = AtRuleRef<'_>> {
        self.at_rules().filter(|rule| rule.kind == AtRuleKind::Page)
    }

    /// `@font-face` rules in cascade order.
    pub fn font_faces(&self) -> impl Iterator<Item = AtRuleRef<'_>> {
        self.at_rules()
            .filter(|rule| rule.kind == AtRuleKind::FontFace)
    }

    /// `@counter-style` rules in cascade order.
    pub fn counter_styles(&self) -> impl Iterator<Item = AtRuleRef<'_>> {
        self.at_rules()
            .filter(|rule| rule.kind == AtRuleKind::CounterStyle)
    }

    /// `@keyframes` rules in cascade order.
    pub fn keyframes(&self) -> impl Iterator<Item = AtRuleRef<'_>> {
        self.at_rules()
            .filter(|rule| rule.kind == AtRuleKind::Keyframes)
    }
}

#[cfg(test)]
mod tests;
