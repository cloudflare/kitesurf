// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Restyles for media queries that a new viewport or color scheme makes true or false. Most of
//! them hold rules for a few elements, and matching all of the page again for those costs as much
//! as its first styles.

use selectors::context::SelectorCaches;
use selectors::matching::{
    matches_selector, MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags,
};
use selectors::parser::{Combinator, Component, Selector, SelectorIter};
use style::context::QuirksMode;
use style::device::Device;
use style::selector_map::{SelectorMap, SelectorMapEntry};
use style::shared_lock::{SharedRwLockReadGuard, StylesheetGuards};
use style::stylesheets::{CssRule, OriginSet};

use crate::rule_change::has_tracked_pseudo;
use crate::selector_features::SelectorFeatures;
use crate::stylo_bridge::with_doc;
use crate::{media_list_matches, Document, NodeId, SelectorImpl};
use crate::{NODE_STYLE_DESCENDANT_DIRTY, NODE_STYLE_DIRTY, NODE_STYLE_SUBTREE_DIRTY};

#[derive(Clone)]
struct FlippedSelector {
    selector: Selector<SelectorImpl>,
    /// Where the part starts that the element itself has to match: after any pseudo-element.
    offset: usize,
}

impl FlippedSelector {
    fn new(selector: &Selector<SelectorImpl>) -> Self {
        let is_pseudo = |part: &Component<SelectorImpl>| {
            matches!(part, Component::Combinator(Combinator::PseudoElement))
        };
        let pseudo = selector.iter_raw_match_order().position(is_pseudo);
        Self {
            selector: selector.clone(),
            offset: pseudo.map_or(0, |at| at + 1),
        }
    }
}

impl SelectorMapEntry for FlippedSelector {
    fn selector(&self) -> SelectorIter<'_, SelectorImpl> {
        self.selector.iter()
    }
}

/// The selectors of all rules that apply on only one of two devices.
pub(crate) struct FlippedRules(SelectorMap<FlippedSelector>);

struct Collector<'a, 'b> {
    old_device: &'a Device,
    new_device: &'a Device,
    quirks_mode: QuirksMode,
    guard: &'a SharedRwLockReadGuard<'b>,
    found: SelectorMap<FlippedSelector>,
}

impl Collector<'_, '_> {
    /// Collect from `rules`, which applied before if `was_on` and apply now if `is_on`. `None` if
    /// a rule flipped that does more than to style the elements that its selectors match.
    fn collect(&mut self, rules: &[CssRule], was_on: bool, is_on: bool) -> Option<()> {
        for rule in rules {
            let (mut was_on, mut is_on) = (was_on, is_on);
            if let CssRule::Media(rule) = rule {
                let queries = rule.media_queries.read_with(self.guard);
                let matches =
                    |device| media_list_matches(queries, device, self.quirks_mode, self.guard);
                was_on = was_on && matches(self.old_device);
                is_on = is_on && matches(self.new_device);
            }
            if !was_on && !is_on {
                continue;
            }
            let has_flipped = was_on != is_on;
            let can_hold_flips = match rule {
                CssRule::Media(_) | CssRule::Supports(_) => true,
                // A layer that comes or goes can change the order of the others.
                CssRule::LayerBlock(_) => !has_flipped,
                CssRule::Style(rule) if has_flipped => {
                    self.add(rule.read_with(self.guard).selectors.slice())?;
                    false
                }
                CssRule::CustomMedia(_) => return None,
                _ if has_flipped => return None,
                _ => false,
            };
            let count = self.found.len();
            self.collect(rule.children(self.guard), was_on, is_on)?;
            if !can_hold_flips && self.found.len() != count {
                return None;
            }
        }
        Some(())
    }

    fn add(&mut self, selectors: &[Selector<SelectorImpl>]) -> Option<()> {
        for selector in selectors {
            let mut features = SelectorFeatures::default();
            selector.visit(&mut features);
            if features.has_relative || !has_tracked_pseudo(selector) {
                return None;
            }
            let entry = FlippedSelector::new(selector);
            self.found.insert(entry, self.quirks_mode).ok()?;
        }
        Some(())
    }
}

impl Document {
    /// Whether the styles are those of the current rules and elements. If they are not, an element
    /// can have styles from a rule that it no longer matches.
    pub(crate) fn has_settled_styles(&self) -> bool {
        let dirty = NODE_STYLE_DIRTY | NODE_STYLE_DESCENDANT_DIRTY | NODE_STYLE_SUBTREE_DIRTY;
        let links = self.links(self.root());
        !self.full_restyle_needed
            && !self.stylist.stylesheets_have_changed()
            && self.style_snapshots.is_none()
            && links.is_some_and(|links| links.flags() & dirty == 0)
    }

    /// The rules that apply on only one of the devices, or `None` if they need a full restyle.
    pub(crate) fn flipped_rules(
        &self,
        origins: OriginSet,
        guard: &SharedRwLockReadGuard,
        old_device: &Device,
    ) -> Option<FlippedRules> {
        if origins != OriginSet::ORIGIN_AUTHOR || self.has_shadow_roots() {
            return None;
        }
        let quirks_mode = self.quirks_mode;
        let new_device = self.stylist.device();
        let mut collector = Collector {
            old_device,
            new_device,
            quirks_mode,
            guard,
            found: SelectorMap::new(),
        };
        for entry in &self.author_stylesheets {
            if entry.disabled {
                continue;
            }
            let media = entry.sheet.media.read_with(guard);
            let matches = |device| media_list_matches(media, device, quirks_mode, guard);
            let contents = entry.sheet.contents.read_with(guard);
            let (was_on, is_on) = (matches(old_device), matches(new_device));
            collector.collect(contents.rules(guard), was_on, is_on)?;
        }
        Some(FlippedRules(collector.found))
    }

    /// Restyle the elements that `rules` match. The stylist reads its sheets again here and not
    /// before the next style resolution, so that later changes are judged by the new rules.
    pub(crate) fn restyle_flipped(&mut self, rules: &FlippedRules) {
        self.note_sand_sheets_changed();
        let guard = self.shared_lock.read();
        self.stylist.flush(&StylesheetGuards::same(&guard));
        drop(guard);
        if rules.0.is_empty() {
            return;
        }
        let found = self.elements_matching(rules);
        if found.is_empty() {
            return;
        }
        for id in found {
            self.mark_node_dirty(id, true, false);
        }
        // Stylo marks the way to elements with viewport units from the root element down, and the
        // walk up from an element stops at such a mark, before it gets to the document.
        self.set_node_flags(self.root(), NODE_STYLE_DESCENDANT_DIRTY);
    }

    /// Elements without a style are left out, as they match all rules when they get one. The
    /// others also note what the selectors looked at, for later changes around them.
    fn elements_matching(&self, rules: &FlippedRules) -> Vec<NodeId> {
        with_doc(self, |scope| {
            let mut caches = SelectorCaches::default();
            let mut context = MatchingContext::new(
                MatchingMode::Normal,
                None,
                &mut caches,
                self.quirks_mode,
                NeedsSelectorFlags::Yes,
                MatchingForInvalidation::No,
            );
            let mut found = Vec::new();
            let mut stack: Vec<NodeId> = self.document_element().into_iter().collect();
            while let Some(id) = stack.pop() {
                if !self.has_computed_style(id) {
                    continue;
                }
                let element = scope.node(id);
                let is_unmatched = rules.0.lookup(element, self.quirks_mode, None, |entry| {
                    !matches_selector(&entry.selector, entry.offset, None, element, &mut context)
                });
                if !is_unmatched {
                    found.push(id);
                }
                crate::flat_tree::for_each_flat_child(self, id, |child| stack.push(child));
            }
            found
        })
    }
}

#[cfg(test)]
mod tests;
