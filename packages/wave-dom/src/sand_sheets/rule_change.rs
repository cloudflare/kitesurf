// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sand twins of the Stylo rule-change path over `SandSheets`.
//! Rules compare by their Sand serialized text; changed rules report the selectors to restyle.

#![allow(dead_code)]

use std::hash::BuildHasher;
use std::sync::Arc;

use rustc_hash::FxHashMap;
use sand::cssom::rule_list::{AtRuleKind, CssRule, RuleBlock, RuleList};
use sand::dom::MediaEnv;
use sand::limits::StyleLimits;
use sand::selectors::{parse_selector_list, CompiledSelector, PseudoElement, SelectorList};
use sand::syntax::{parse_stylesheet, Rule as SyntaxRule};

use crate::linked_rules::SheetSource;
use crate::NodeId;

use super::{SandSheets, SheetKey, SheetSpec};

const MAX_JUDGED_DEPTH: usize = 64;

fn rule_iter(list: &RuleList) -> impl Iterator<Item = &CssRule> + '_ {
    (0..list.len()).filter_map(move |at| list.get(at))
}

fn rule_hash(rule: &CssRule) -> u64 {
    foldhash::quality::FixedState::default().hash_one(rule.css_text())
}

fn list_hashes(list: &RuleList) -> Vec<u64> {
    rule_iter(list).map(rule_hash).collect()
}

/// Whether every syntax rule became a Sand rule, as `RuleList::parse` drops rejected ones.
fn rules_line_up(css: &str, list: &RuleList, limits: &StyleLimits) -> bool {
    syntax_rule_count(&parse_stylesheet(css, limits).rules) == list_rule_count(list)
}

fn syntax_rule_count(rules: &[SyntaxRule]) -> usize {
    rules
        .iter()
        .map(|rule| match rule {
            SyntaxRule::Style(style) => {
                usize::from(!style.selector_span.is_empty())
                    + syntax_rule_count(&style.nested_rules)
            }
            SyntaxRule::At(at) => 1 + syntax_rule_count(&at.nested_rules),
        })
        .sum()
}

fn list_rule_count(list: &RuleList) -> usize {
    rule_iter(list)
        .map(|rule| {
            let nested = match rule {
                CssRule::Style { nested, .. } => Some(nested),
                CssRule::At {
                    block: RuleBlock::Rules(nested),
                    ..
                } => Some(nested),
                _ => None,
            };
            1 + nested.map_or(0, list_rule_count)
        })
        .sum()
}

fn parsed_rules(css: &str, limits: &StyleLimits) -> Option<RuleList> {
    let list = RuleList::parse(css, limits);
    rules_line_up(css, &list, limits).then_some(list)
}

/// For each new text the old rule with that text, as long as both keep their order.
fn align(old: &[u64], new: &[u64]) -> Vec<Option<usize>> {
    if old.is_empty() {
        return vec![None; new.len()];
    }
    if new.is_empty() {
        return Vec::new();
    }
    if old == new {
        return (0..new.len()).map(Some).collect();
    }
    let mut positions: FxHashMap<u64, Vec<usize>> = FxHashMap::default();
    for (index, hash) in old.iter().enumerate() {
        positions.entry(*hash).or_default().push(index);
    }
    let mut cursor: FxHashMap<u64, usize> = FxHashMap::default();
    let mut next = 0;
    let mut kept = Vec::with_capacity(new.len());
    for hash in new {
        let found = positions.get(hash).and_then(|indexes| {
            let at = cursor.entry(*hash).or_insert(0);
            while *at < indexes.len() && indexes[*at] < next {
                *at += 1;
            }
            indexes.get(*at).copied()
        });
        next = found.map_or(next, |found| found + 1);
        kept.push(found);
    }
    kept
}

fn removed_rules(old: &RuleList, kept: &[Option<usize>]) -> Vec<CssRule> {
    let mut kept = kept.iter().flatten().copied().peekable();
    rule_iter(old)
        .enumerate()
        .filter(|(at, _)| kept.next_if_eq(at).is_none())
        .map(|(_, rule)| rule.clone())
        .collect()
}

/// Whether a changed rule can affect only the elements that it matches.
pub(crate) fn is_judged(rule: &CssRule, limits: &StyleLimits) -> bool {
    is_judged_at(rule, limits, 0)
}

fn is_judged_at(rule: &CssRule, limits: &StyleLimits, depth: usize) -> bool {
    if depth > MAX_JUDGED_DEPTH {
        return false;
    }
    match rule {
        CssRule::Style {
            selector, nested, ..
        } => {
            parse_selector_list(selector, limits)
                .is_ok_and(|list| list.selectors.iter().all(has_tracked_pseudo))
                && rules_judged(nested, limits, depth + 1)
        }
        CssRule::At { kind, block, .. } => {
            let known = matches!(
                kind,
                AtRuleKind::Media
                    | AtRuleKind::Supports
                    | AtRuleKind::LayerBlock
                    | AtRuleKind::LayerStatement
            );
            known
                && match block {
                    RuleBlock::Rules(nested) => rules_judged(nested, limits, depth + 1),
                    _ => true,
                }
        }
    }
}

fn rules_judged(list: &RuleList, limits: &StyleLimits, depth: usize) -> bool {
    rule_iter(list).all(|rule| is_judged_at(rule, limits, depth))
}

/// A restyle reaches these pseudo-elements; boxes and paint ask for the others when needed.
pub(crate) fn has_tracked_pseudo(selector: &CompiledSelector) -> bool {
    matches!(
        selector.pseudo_element,
        None | Some(PseudoElement::Before | PseudoElement::After | PseudoElement::Marker)
    )
}

fn has_keyframes(rules: &[CssRule]) -> bool {
    rules.iter().any(|rule| {
        matches!(
            rule,
            CssRule::At {
                kind: AtRuleKind::Keyframes,
                ..
            }
        )
    })
}

fn has_page_wide_rules(rule: &CssRule) -> bool {
    match rule {
        CssRule::At {
            kind: AtRuleKind::CounterStyle | AtRuleKind::FontFace | AtRuleKind::Property,
            ..
        } => true,
        CssRule::Style { nested, .. } => rule_iter(nested).any(has_page_wide_rules),
        CssRule::At {
            block: RuleBlock::Rules(nested),
            ..
        } => rule_iter(nested).any(has_page_wide_rules),
        _ => false,
    }
}

/// The selectors of the changed rules, for a caller that restyles only what they can match.
pub(crate) fn report_changed_rules(
    added: &[CssRule],
    removed: &[CssRule],
    limits: &StyleLimits,
) -> Vec<SelectorList> {
    let mut lists = Vec::new();
    for rule in added.iter().chain(removed) {
        collect_selectors(rule, limits, &mut lists);
    }
    lists
}

fn collect_selectors(rule: &CssRule, limits: &StyleLimits, out: &mut Vec<SelectorList>) {
    let nested = match rule {
        CssRule::Style {
            selector, nested, ..
        } => {
            if let Ok(list) = parse_selector_list(selector, limits) {
                out.push(list);
            }
            Some(nested)
        }
        CssRule::At {
            kind: AtRuleKind::Keyframes,
            ..
        } => None,
        CssRule::At {
            block: RuleBlock::Rules(nested),
            ..
        } => Some(nested),
        _ => None,
    };
    if let Some(nested) = nested {
        for rule in rule_iter(nested) {
            collect_selectors(rule, limits, out);
        }
    }
}

pub(crate) struct RuleChange {
    key: SheetKey,
    css: Arc<str>,
    added: Vec<CssRule>,
    removed: Vec<CssRule>,
}

pub(crate) struct AppliedRuleChange {
    pub is_local: bool,
    pub page_wide: bool,
    pub keyframes: bool,
    pub changed: bool,
    pub changed_selectors: Vec<SelectorList>,
}

impl SandSheets {
    /// How `source` changes the rules of the sheet that `node` owns, or `None` for a new sheet.
    pub(crate) fn rule_change(&self, node: NodeId, source: &SheetSource) -> Option<RuleChange> {
        let idx = self
            .entries
            .iter()
            .position(|entry| entry.owner == Some(node) && entry.import_parent.is_none())?;
        let entry = &self.entries[idx];
        if entry.disabled
            || entry.media.as_deref() != source.media.as_deref()
            || entry.base.as_ref() != source.base.as_ref()
        {
            return None;
        }
        let old_rules = parsed_rules(entry.css.as_ref(), &self.limits)?;
        let new_rules = parsed_rules(source.css.as_ref(), &self.limits)?;
        let kept = align(&list_hashes(&old_rules), &list_hashes(&new_rules));
        let added = rule_iter(&new_rules)
            .enumerate()
            .filter(|(at, _)| kept.get(*at).copied().flatten().is_none())
            .map(|(_, rule)| rule.clone())
            .collect();
        let removed = removed_rules(&old_rules, &kept);
        Some(RuleChange {
            key: SheetKey(entry.key),
            css: Arc::from(source.css.as_ref()),
            added,
            removed,
        })
    }

    /// Whether a change affects only elements that its rules match, as a class change does.
    pub(crate) fn is_local_change(
        &self,
        change: &RuleChange,
        animated: impl Fn(&str) -> bool,
    ) -> bool {
        !self.full_restyle
            && self.rules_are_local(change.added.iter().chain(&change.removed), &animated)
    }

    fn rules_are_local<'r>(
        &self,
        rules: impl Iterator<Item = &'r CssRule>,
        animated: &impl Fn(&str) -> bool,
    ) -> bool {
        let mut keyframes = Vec::new();
        for rule in rules {
            if let CssRule::At {
                kind: AtRuleKind::Keyframes,
                prelude,
                ..
            } = rule
            {
                let name = prelude.trim().trim_matches(|c| c == '"' || c == '\'');
                keyframes.push(name.to_owned());
            } else if !is_judged(rule, &self.limits) {
                return false;
            }
        }
        keyframes.is_empty() || !keyframes.iter().any(|name| animated(name))
    }

    /// Adds a new sheet; reports the selectors to restyle when its rules are local.
    pub(crate) fn add_local_sheet(
        &mut self,
        spec: SheetSpec<'_>,
        env: &dyn MediaEnv,
        animated: impl Fn(&str) -> bool,
    ) -> (SheetKey, AppliedRuleChange) {
        let css = spec.css.clone();
        let parsed = parsed_rules(&css, &self.limits);
        let rules: Vec<CssRule> = parsed
            .as_ref()
            .map_or_else(Vec::new, |list| rule_iter(list).cloned().collect());
        let had_full = self.full_restyle;
        let is_local =
            parsed.is_some() && !had_full && self.rules_are_local(rules.iter(), &animated);
        let page_wide = rules.iter().any(has_page_wide_rules);
        let changed = parsed.is_some() && !rules.is_empty();
        let keyframes = has_keyframes(&rules);
        let changed_selectors = report_changed_rules(&rules, &[], &self.limits);
        let key = self.add_sheet(spec, env);
        if is_local && !page_wide {
            self.full_restyle = false;
        }
        let outcome = AppliedRuleChange {
            is_local,
            page_wide,
            keyframes,
            changed,
            changed_selectors,
        };
        (key, outcome)
    }

    pub(crate) fn apply_rule_change(
        &mut self,
        change: RuleChange,
        env: &dyn MediaEnv,
        animated: impl Fn(&str) -> bool,
    ) -> AppliedRuleChange {
        let is_local = self.is_local_change(&change, &animated);
        let changed = !change.added.is_empty() || !change.removed.is_empty();
        let page_wide = change
            .added
            .iter()
            .chain(&change.removed)
            .any(has_page_wide_rules);
        let keyframes = has_keyframes(&change.added) || has_keyframes(&change.removed);
        let changed_selectors = if changed {
            report_changed_rules(&change.added, &change.removed, &self.limits)
        } else {
            Vec::new()
        };
        let idx = self.index_of(change.key).expect("sheet");
        self.entries[idx].css = change.css;
        if changed {
            self.deactivate(idx);
            self.activate(idx, env);
            self.dirty = true;
            if !is_local || page_wide {
                self.full_restyle = true;
            }
        }
        AppliedRuleChange {
            is_local,
            page_wide,
            keyframes,
            changed,
            changed_selectors,
        }
    }
}

#[cfg(test)]
mod tests;
