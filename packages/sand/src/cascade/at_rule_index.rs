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
mod tests {
    use super::*;
    use crate::dom::{DefaultMediaEnv, MediaType};

    fn build(css: &str, media: &DefaultMediaEnv, owner: Option<NodeId>) -> RuleIndex {
        let mut index = RuleIndex::default();
        index
            .append_sheet(css, Origin::Author, owner, media, &StyleLimits::default())
            .expect("sheet slot");
        index.publish();
        index
    }

    fn kinds(index: &RuleIndex) -> Vec<AtRuleKind> {
        index.at_rules().map(|rule| rule.kind).collect()
    }

    #[test]
    fn collects_each_kind_in_order() {
        let css = "@page :first { margin: 1cm } \
                   @font-face { font-family: \"A\"; src: url(a.woff) } \
                   @counter-style thumbs { system: cyclic; symbols: \"x\"; suffix: \" \"; } \
                   @keyframes spin { from { opacity: 0; } to { opacity: 1; } }";
        let index = build(css, &DefaultMediaEnv::default(), None);
        assert_eq!(
            kinds(&index),
            vec![
                AtRuleKind::Page,
                AtRuleKind::FontFace,
                AtRuleKind::CounterStyle,
                AtRuleKind::Keyframes,
            ]
        );
        let values: Vec<_> = index.at_rules().map(|rule| rule.value).collect();
        assert!(matches!(values[0], AtRuleValue::Page { rule: Some(_), .. }));
        assert!(matches!(values[1], AtRuleValue::FontFace(_)));
        assert!(matches!(values[2], AtRuleValue::CounterStyle(_)));
        assert!(matches!(values[3], AtRuleValue::Keyframes(_)));
        assert_eq!(index.page_rules().count(), 1);
        assert_eq!(index.font_faces().count(), 1);
        assert_eq!(index.counter_styles().count(), 1);
        assert_eq!(index.keyframes().count(), 1);
    }

    #[test]
    fn follows_media_conditions() {
        let css = "@media print { @page { margin: 1cm } } \
                   @media screen { @font-face { font-family: \"A\"; src: url(a.woff) } }";
        let screen = DefaultMediaEnv::default();
        assert_eq!(
            kinds(&build(css, &screen, None)),
            vec![AtRuleKind::FontFace]
        );
        let print = DefaultMediaEnv {
            media_type: MediaType::Print,
            ..Default::default()
        };
        assert_eq!(kinds(&build(css, &print, None)), vec![AtRuleKind::Page]);
    }

    #[test]
    fn removed_sheet_drops_its_rules() {
        let media = DefaultMediaEnv::default();
        let limits = StyleLimits::default();
        let mut index = RuleIndex::default();
        let slot = index
            .append_sheet(
                "@page { margin: 1cm }",
                Origin::Author,
                None,
                &media,
                &limits,
            )
            .expect("sheet slot");
        index.publish();
        assert_eq!(kinds(&index), vec![AtRuleKind::Page]);
        assert!(index.remove_sheet(slot));
        index.publish();
        assert!(index.at_rules().next().is_none());
    }

    #[test]
    fn keeps_the_owner_tree() {
        let shadow = NodeId(7);
        let css = "@font-face { font-family: \"S\"; src: url(s.woff) }";
        let index = build(css, &DefaultMediaEnv::default(), Some(shadow));
        let rule = index.at_rules().next().expect("font face");
        assert_eq!(rule.owner, Some(shadow));
        assert_eq!(rule.kind, AtRuleKind::FontFace);
    }
}
