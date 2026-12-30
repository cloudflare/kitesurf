// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Skipping the contents of offscreen content-visibility auto elements.

use rustc_hash::FxHashSet;

use wave_dom::flat_tree::{for_each_flat_child, light_children};
use wave_dom::{Document, NodeId};
use wave_text::TextContext;

use crate::box_builder::{build_children, element_box_style, NewChildren};
use crate::fragment::FragmentTree;
use crate::in_place::is_plain_parent;
use crate::query::ScrollState;
use crate::box_tree::BoxKind;
use crate::style_extract::{PositionKind, FLAG_SKIPS_CONTENTS};
use crate::BoxId;
use crate::FragmentId;
use crate::LayoutEngine;
use crate::intersects_range;

/// Per-fragment answers of the `content-visibility: auto` band test at one scroll state.
#[derive(Debug, Default)]
pub(super) struct AutoBandCache {
    scroll: Option<ScrollState>,
    /// 0 unknown, 1 outside the band, 2 inside it, indexed by fragment index.
    hits: Vec<u8>,
}

impl AutoBandCache {
    /// Keep the answers only for the same scroll, then make room for `slots` fragments.
    pub(super) fn prepare(&mut self, scroll: &ScrollState, slots: usize) {
        if self.scroll.as_ref() != Some(scroll) {
            self.scroll = Some(scroll.clone());
            self.hits.clear();
        }
        self.hits.resize(slots, 0);
    }

    pub(super) fn clear(&mut self) {
        self.scroll = None;
        self.hits.clear();
    }

    pub(super) fn shrink(&mut self) {
        self.hits.shrink_to_fit();
    }

    /// Whether `frag`'s border box reaches the band, remembering the answer for this scroll.
    fn in_band(
        &mut self,
        tree: &FragmentTree,
        frag: FragmentId,
        scroll: &ScrollState,
        band: (f32, f32),
    ) -> bool {
        let index = frag.index() as usize;
        if let Some(&known) = self.hits.get(index) {
            if known != 0 {
                return known == 2;
            }
        }
        let reaches = crate::query::absolute_border_rect(tree, frag, scroll)
            .is_some_and(|rect| intersects_range(rect.y, rect.height, band));
        if let Some(slot) = self.hits.get_mut(index) {
            *slot = if reaches { 2 } else { 1 };
        }
        reaches
    }
}

impl LayoutEngine {
    /// Push the `auto` skip set to `doc` so Stylo leaves the offscreen subtrees unstyled.
    /// Returns true when a subtree was unlocked and needs a style pass before its boxes are built.
    pub fn sync_style_skips(&self, doc: &mut Document) -> bool {
        doc.sync_style_skipped(&self.auto_skipped, |node| {
            self.auto_skipped.contains(&node) && !self.auto_materialized.contains(&node)
        })
    }

    /// Fill `skipped` with the `content-visibility: auto` elements whose border boxes lie
    /// outside the band around the scroll position: 1.5 viewport heights above it and 2.5 below.
    fn compute_auto_skipped(
        &self,
        skipped: &mut FxHashSet<NodeId>,
        mut band_cache: Option<&mut AutoBandCache>,
    ) {
        skipped.clear();
        let height = self.fragments.viewport().height.max(1.0);
        let band = (-1.5 * height, 2.5 * height);
        let keep = self.inline_keep_extent;
        let forced_empty = self.auto_forced.is_empty();
        for &node in self.boxes.auto_nodes() {
            if !forced_empty && self.auto_forced.contains(&node) {
                continue;
            }
            let mut relevant = false;
            for &frag in self.fragments.fragments_for_node(node) {
                if let Some(rows) = keep {
                    let in_keep = crate::query::absolute_layout_rect(&self.fragments, frag)
                        .is_some_and(|rect| intersects_range(rect.y, rect.height, rows));
                    if in_keep {
                        relevant = true;
                        break;
                    }
                }
                let in_band = match band_cache.as_mut() {
                    Some(cache) => cache.in_band(&self.fragments, frag, &self.scroll, band),
                    None => crate::query::absolute_border_rect(&self.fragments, frag, &self.scroll)
                        .is_some_and(|rect| intersects_range(rect.y, rect.height, band)),
                };
                if in_band {
                    relevant = true;
                    break;
                }
            }
            if !relevant {
                skipped.insert(node);
            }
        }
    }

    /// Recompute the skipped `auto` set and return whether it changed.
    pub(super) fn refresh_auto_skipped(&mut self) -> bool {
        self.auto_band.clear();
        self.refresh_auto_skipped_with(None)
    }

    pub(super) fn refresh_auto_skipped_with(
        &mut self,
        band_cache: Option<&mut AutoBandCache>,
    ) -> bool {
        if self.boxes.auto_nodes().is_empty() || self.inline_eviction_disabled {
            if self.auto_skipped.is_empty() {
                return false;
            }
            self.auto_skipped.clear();
            if !self.auto_materialized.is_empty() {
                self.auto_materialized.clear();
                self.auto_boxes_dirty = true;
            }
            self.auto_pending = !self.auto_skipped_applied.is_empty();
            return true;
        }
        let mut next = std::mem::take(&mut self.auto_scratch);
        self.compute_auto_skipped(&mut next, band_cache);
        if next == self.auto_skipped {
            self.auto_scratch = next;
            return false;
        }
        std::mem::swap(&mut self.auto_skipped, &mut next);
        self.auto_scratch = next;
        let materialized = self.auto_materialized.len();
        self.auto_materialized
            .retain(|node| self.auto_skipped.contains(node));
        if self.auto_materialized.len() != materialized {
            self.auto_boxes_dirty = true;
        }
        self.auto_pending = self.auto_skipped != self.auto_skipped_applied;
        true
    }

    /// Recompute which `auto` elements skip their contents and return whether the current
    /// boxes still need to change.
    pub fn recheck_auto_visibility(&mut self) -> bool {
        self.refresh_auto_skipped();
        self.auto_pending
    }

    /// Whether the current boxes skip a different set than the last layout asked for.
    pub fn auto_visibility_changed(&self) -> bool {
        self.auto_pending
    }

    /// Whether the `auto` element of `node` currently skips its contents.
    pub fn is_auto_skipped(&self, node: NodeId) -> bool {
        self.auto_skipped.contains(&node)
    }

    /// Build and lay out the descendants of the offscreen `auto` boxes that hold `node`, so a
    /// geometry read inside a skipped box matches the browser. The boxes stay skipped.
    pub fn ensure_skipped_descendant_laid_out(
        &mut self,
        doc: &mut Document,
        text: &mut TextContext,
        node: NodeId,
    ) -> bool {
        self.details_keep = true;
        let opened_details = self.open_closed_details_content(doc, text, node);
        let mut opened = FxHashSet::default();
        // A skipped box in another one is only known once that one is laid out.
        while let Some(open) = self.open_skipped_ancestor(doc, node, &mut opened) {
            if self.sync_style_skips(doc) {
                doc.resolve_unlocked_styles();
            }
            let in_place = self.has_laid_out
                && self.round_grid.is_none()
                && !self.boxes.uses_anchors()
                && self.build_auto_children(doc, text, open)
                && self.auto_children_plain(open)
                && self.lay_out_auto_box(doc, text, open)
                && !self.refresh_auto_skipped();
            if !in_place {
                // Built children already in the old boxes, so their cached layouts no longer match.
                if let Some(box_id) = self.auto_box_of(open) {
                    self.cache.prepared.forget_around(&self.boxes, box_id);
                    let mut current = Some(box_id);
                    while let Some(id) = current {
                        self.cache.invalidate_box(id);
                        current = self.boxes.get(id).and_then(|node| node.parent);
                    }
                }
                self.auto_boxes_dirty = true;
                self.layout_pass(doc, text, true);
            }
        }
        let opened_late = self.open_closed_details_content(doc, text, node);
        self.details_keep = false;
        opened_details || opened_late || !opened.is_empty()
    }

    /// Lay out the closed `<details>` around `node` that the boxes left out.
    fn open_closed_details_content(
        &mut self,
        doc: &mut Document,
        text: &mut TextContext,
        node: NodeId,
    ) -> bool {
        if !self.boxes.skipped_details || !self.fragments.fragments_for_node(node).is_empty() {
            return false;
        }
        let ancestors = crate::box_builder::closed_details_ancestors(doc, node);
        let first = self.details_opened.is_empty();
        let mut failed = false;
        for details in ancestors.into_iter().rev() {
            if !self.details_opened.contains(&details) {
                self.details_opened.insert(details);
                self.boxes.details_opened = self.details_opened.clone();
            }
            if self.auto_box_of(details).is_some()
                && !self.boxes.skips_auto_children(details)
                && !self.open_details_in_place(doc, text, details)
            {
                failed = true;
                break;
            }
        }
        if failed {
            let all = doc.query_selector_all(doc.root(), "details");
            self.details_opened.extend(all.unwrap_or_default());
            self.auto_boxes_dirty = true;
            self.layout_pass(doc, text, true);
            return true;
        }
        first && !self.details_opened.is_empty()
    }

    fn open_details_in_place(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        node: NodeId,
    ) -> bool {
        let box_id = self.auto_box_of(node).filter(|&id| {
            self.boxes
                .get(id)
                .is_some_and(|b| b.kind.is_block_container())
        });
        let Some(box_id) = box_id else {
            return false;
        };
        let Some(wrapper) = self.boxes.children(box_id).find(|&id| {
            self.boxes.get(id).is_some_and(|b| b.node_id.is_none())
                && self.boxes.style(id).is_some_and(|s| s.skips_contents())
        }) else {
            return false;
        };
        let wrapper_node = self.boxes.get(wrapper);
        if wrapper_node.is_some_and(|b| b.first_child.is_some()) {
            return true;
        }
        if !self.has_laid_out
            || self.round_grid.is_some()
            || self.boxes.uses_anchors()
            || doc.has_unplaced_change()
            || doc.may_have_pseudo_rules(&style::selector_parser::PseudoElement::FirstLetter)
            || doc.may_have_pseudo_rules(&style::selector_parser::PseudoElement::FirstLine)
        {
            return false;
        }
        self.boxes.details_opened = self.details_opened.clone();
        let summary = light_children(doc, node)
            .find(|&child| doc.html_tag(child).is_some_and(|tag| &**tag == "summary"));
        let nodes: Vec<NodeId> = light_children(doc, node)
            .filter(|&child| Some(child) != summary)
            .collect();
        let fonts = Some(&text.fonts);
        let Some(new) = build_children(&mut self.boxes, doc, fonts, wrapper, &nodes, None) else {
            return false;
        };
        if !self.details_children_fit(&new) {
            return false;
        }
        self.boxes.replace_between(wrapper, None, None, &new.boxes);
        self.lay_out_auto_box(doc, text, node)
    }

    /// Whether new children of a closed `<details>` wrapper can be laid out as a full build does.
    /// Its raw children are not run-wrapped, so the wrapper's own run boxes are fine.
    fn details_children_fit(&self, new: &NewChildren) -> bool {
        !new.reads_outside
            && !new.has_loose_items
            && !new.has_loose_numbers
            && !self.boxes.counters().are_read(new.changed_after)
            && !self.boxes.has_ruby()
            && !self.boxes.has_split_inlines()
    }

    fn built_children_fit(&self, block: BoxId, new: &NewChildren) -> bool {
        !new.reads_outside
            && !new.has_loose_items
            && !new.has_loose_numbers
            && !self.boxes.counters().are_read(new.changed_after)
            && !self.boxes.has_ruby()
            && !self.boxes.has_split_inlines()
            && self.auto_children_fit(block, &new.boxes)
    }

    /// Mark the skipped box around `node` to be laid out. A box in `opened` is not marked again.
    fn open_skipped_ancestor(
        &mut self,
        doc: &Document,
        node: NodeId,
        opened: &mut FxHashSet<NodeId>,
    ) -> Option<NodeId> {
        if self.auto_skipped.is_empty() || !self.fragments.fragments_for_node(node).is_empty() {
            return None;
        }
        let mut found = None;
        let mut cur = doc.links(node).and_then(|l| l.parent);
        while let Some(id) = cur {
            let is_new = self.auto_skipped.contains(&id) && !opened.contains(&id);
            if is_new && self.auto_materialized.insert(id) {
                opened.insert(id);
                found = Some(id);
            }
            cur = doc.links(id).and_then(|l| l.parent);
        }
        found
    }

    /// Build the children of a skipped `auto` element whose box exists without them, and link
    /// them into the box tree. Returns false when that cannot be done in place.
    pub(super) fn build_auto_children(
        &mut self,
        doc: &Document,
        text: &TextContext,
        node: NodeId,
    ) -> bool {
        let Some(box_id) = self.auto_box_of(node) else {
            return false;
        };
        let Some(box_node) = self.boxes.get(box_id) else {
            return false;
        };
        if box_node.kind != BoxKind::Block {
            return false;
        }
        if box_node.first_child.is_some() {
            // Generated children alone do not mean the DOM children are there.
            return self
                .boxes
                .children(box_id)
                .any(|id| self.boxes.made_by(id).is_none());
        }
        if doc.has_unplaced_change()
            || !is_plain_parent(doc, node)
            || doc.may_have_pseudo_rules(&style::selector_parser::PseudoElement::FirstLetter)
            || doc.may_have_pseudo_rules(&style::selector_parser::PseudoElement::FirstLine)
        {
            return false;
        }
        let (mut added_skipped, mut added_applied) = (Vec::new(), Vec::new());
        let mut stack = vec![node];
        while let Some(parent) = stack.pop() {
            for_each_flat_child(doc, parent, |id| {
                if doc.element(id).is_none() {
                    return;
                }
                let state = doc.with_computed_style(id, |cv| {
                    let is_auto = *cv.get_content_visibility()
                        == style::values::computed::ContentVisibility::Auto;
                    (is_auto, cv.get_box().display.is_none())
                });
                let (is_auto, is_none) = state.unwrap_or((false, true));
                if is_auto {
                    if self.auto_skipped.insert(id) {
                        added_skipped.push(id);
                    }
                    if self.auto_skipped_applied.insert(id) {
                        added_applied.push(id);
                    }
                } else if !is_none {
                    stack.push(id);
                }
            });
        }
        self.boxes.set_auto_skipped(self.auto_skipped.clone());
        self.boxes
            .set_auto_materialized(self.auto_materialized.clone());
        self.boxes.details_opened = self.details_opened.clone();
        let mut nodes = Vec::new();
        for_each_flat_child(doc, node, |child| nodes.push(child));
        let fonts = Some(&text.fonts);
        let new = build_children(&mut self.boxes, doc, fonts, box_id, &nodes, None);
        let fit = new.filter(|new| self.built_children_fit(box_id, new));
        let Some(new) = fit else {
            self.restore_auto_skips(&added_skipped, &added_applied);
            return false;
        };
        if new.boxes.is_empty() {
            return true;
        }
        self.boxes.replace_between(box_id, None, None, &new.boxes);
        true
    }

    fn auto_box_of(&self, node: NodeId) -> Option<BoxId> {
        let &[frag] = self.fragments.fragments_for_node(node) else {
            return None;
        };
        let box_id = self.fragments.get(frag)?.box_id;
        (self.boxes.get(box_id)?.node_id == Some(node)).then_some(box_id)
    }

    /// Whether `boxes` match the children a full build gives `box_id`. `build_children` wraps
    /// inline runs even when the block holds no block, and a full build leaves them unwrapped.
    fn auto_children_fit(&self, box_id: BoxId, boxes: &[BoxId]) -> bool {
        if boxes.is_empty() || self.boxes.style(box_id).is_some_and(|s| s.is_multicol()) {
            return true;
        }
        let is_run_or_oof = |&id: &BoxId| {
            self.boxes.get(id).is_some_and(|node| {
                let style = self.boxes.style_by_id(node.style_id);
                let is_oof = matches!(style.position, PositionKind::Absolute | PositionKind::Fixed);
                is_oof
                    || (node.kind == BoxKind::AnonymousBlock
                        && node.node_id.is_none()
                        && self.boxes.made_by(id).is_none())
            })
        };
        !boxes.iter().all(is_run_or_oof)
    }

    /// Undo the `auto` entries that a refused build added, so the following full build skips
    /// only what the old boxes did.
    fn restore_auto_skips(&mut self, skipped: &[NodeId], applied: &[NodeId]) {
        for &node in skipped {
            self.auto_skipped.remove(&node);
        }
        for &node in applied {
            self.auto_skipped_applied.remove(&node);
        }
        self.boxes.set_auto_skipped(self.auto_skipped.clone());
        self.boxes
            .set_auto_materialized(self.auto_materialized.clone());
    }

    /// Whether the children of the `auto` box of `node` are plain blocks in flow, which an
    /// in-place layout of the box can place without a full pass.
    fn auto_children_plain(&self, node: NodeId) -> bool {
        let Some(box_id) = self.auto_box_of(node) else {
            return false;
        };
        let mut cur = self.boxes.get(box_id).and_then(|b| b.first_child);
        let (mut count, mut any_node) = (0usize, false);
        while let Some(id) = cur {
            if !self.boxes.is_made_of_nodes(id) || !self.is_block_in_flow(id) {
                return false;
            }
            any_node |= self.boxes.get(id).is_some_and(|n| n.node_id.is_some());
            count += 1;
            cur = self.boxes.get(id).and_then(|n| n.next_sibling);
        }
        count == 0 || any_node
    }

    /// Lay out the `auto` box around `node` whose children were just built, in the space it had,
    /// and move the new content into its fragment. Returns false when the result reaches outside.
    fn lay_out_auto_box(&mut self, doc: &Document, text: &mut TextContext, node: NodeId) -> bool {
        let parent = |id: NodeId| doc.links(id).and_then(|l| l.parent);
        let Some(target) = std::iter::successors(Some(node), |&id| parent(id)).find(|&id| {
            self.fragments
                .fragments_for_node(id)
                .iter()
                .any(|&f| self.fragments.flow(f).is_some())
        }) else {
            return false;
        };
        let &[frag] = self.fragments.fragments_for_node(target) else {
            return false;
        };
        let Some(old) = self.fragments.get(frag).copied() else {
            return false;
        };
        let Some(flow) = self.fragments.flow(frag) else {
            return false;
        };
        let abs_y = self.cumulative_origins(frag).1;
        let mut space = flow.space_at(abs_y);
        let parent_origin = old
            .parent
            .map_or((0.0, 0.0, 0.0, 0.0), |p| self.cumulative_origins(p));
        let reach = old.border_rect.height + space.top_strut.sum().abs() + 1.0;
        let band = space.keep_inline_band;
        space.keep_inline_band = (band.0.min(abs_y - reach), band.1.max(abs_y + reach));
        let before = self.fragments.mark();
        let laid = self.lay_out_with_sizes(doc, text, old.box_id, &space, &mut Box::default());
        let (new_id, is_complete) = laid;
        let ok = is_complete
            && self
                .fragments
                .get(new_id)
                .is_some_and(|f| f.border_size() == old.border_size());
        if !ok {
            self.fragments.rollback(before);
            return false;
        }
        // The new fragment starts at its own origin, and the size is the same.
        let rect = old.border_rect;
        self.fragments.replace_fragment_content(frag, new_id);
        self.fragments
            .lined_fragments_since(&before, frag, &mut self.shaped_text);
        let grid = self.round_grid.unwrap_or(crate::round_grid::LAYOUT_UNIT);
        let (tree, boxes, backup) = (&mut self.fragments, &self.boxes, &mut self.round_backup);
        crate::round_grid::round_subtree(tree, boxes, grid, backup, frag, rect, parent_origin);
        self.cache.forget_layout(old.box_id);
        self.places.take();
        true
    }

    /// Keep the `auto` elements around the focused `node` laid out while it holds focus.
    /// The walk is over DOM ancestors, because a skipped `auto` box builds no child boxes.
    pub fn set_auto_focus(&mut self, dom: &Document, node: Option<NodeId>) -> bool {
        let mut forced = FxHashSet::default();
        if let Some(node) = node {
            let mut cur = Some(node);
            while let Some(id) = cur {
                if self.boxes.auto_nodes().contains(&id) {
                    forced.insert(id);
                }
                cur = dom.links(id).and_then(|links| links.parent);
            }
        }
        if forced == self.auto_forced {
            return false;
        }
        self.auto_forced = forced;
        self.recheck_auto_visibility()
    }

    /// Remember the content size of every `auto` element that the last layout rendered.
    pub(super) fn record_auto_sizes(&mut self) {
        if self.boxes.auto_nodes().is_empty() {
            return;
        }
        let mut updates: Vec<(NodeId, (f32, f32))> = Vec::new();
        for &node in self.boxes.auto_nodes() {
            if self.auto_skipped.contains(&node) {
                continue;
            }
            let Some(&frag) = self.fragments.fragments_for_node(node).first() else {
                continue;
            };
            let mut skipped_ancestor = false;
            let mut current = Some(frag);
            while let Some(id) = current {
                let Some(fragment) = self.fragments.get(id) else {
                    break;
                };
                if fragment.skips_contents() {
                    skipped_ancestor = true;
                    break;
                }
                current = fragment.parent;
            }
            if skipped_ancestor {
                continue;
            }
            let Some(fragment) = self.fragments.get(frag) else {
                continue;
            };
            let rect = fragment.content_rect(&self.fragments);
            let size = (rect.width.max(0.0), rect.height.max(0.0));
            let is_changed = self.boxes.auto_size(node).map_or(true, |old| {
                (old.0 - size.0).abs() > 0.001 || (old.1 - size.1).abs() > 0.001
            });
            if is_changed {
                updates.push((node, size));
            }
        }
        for (node, size) in updates {
            self.auto_sizes.insert(node, size);
            self.boxes.set_auto_size(node, size);
        }
    }

    /// True when an `auto` box skipped when the boxes were built is now unskipped, so its
    /// children have to be built again.
    pub(super) fn auto_unskips(&self) -> bool {
        self.auto_skipped_applied
            .difference(&self.auto_skipped)
            .next()
            .is_some()
    }

    /// Give the `auto` boxes whose visibility flipped their new styles in place. Their cached
    /// layouts and those of their ancestors are dropped; everything else keeps its layout.
    pub(super) fn restyle_auto_boxes(&mut self, doc: &Document) {
        if !self.auto_pending {
            return;
        }
        let flipped: Vec<NodeId> = self
            .auto_skipped
            .symmetric_difference(&self.auto_skipped_applied)
            .copied()
            .collect();
        let mut boxes: Vec<BoxId> = Vec::new();
        for node in flipped {
            for &frag in self.fragments.fragments_for_node(node) {
                if let Some(box_id) = self.fragments.get(frag).map(|fragment| fragment.box_id) {
                    if !boxes.contains(&box_id) {
                        boxes.push(box_id);
                    }
                }
            }
        }
        let mut updates = Vec::new();
        for box_id in boxes {
            let Some(node) = self.boxes.get(box_id).and_then(|node| node.node_id) else {
                continue;
            };
            let Some(el) = doc.element(node) else {
                continue;
            };
            let Some(style) = doc.with_computed_style(node, |computed| {
                let mut style = element_box_style(doc, node, el, computed);
                if self.auto_skipped.contains(&node) {
                    style.skip_auto_contents();
                    if let Some(size) = self.auto_sizes.get(&node).copied() {
                        style.apply_remembered_size(size);
                    }
                }
                style
            }) else {
                continue;
            };
            let hash = style.hash64();
            let sid = self
                .boxes
                .find_style_with_hash(&style, hash)
                .unwrap_or_else(|| self.boxes.push_style_hashed(style, hash));
            updates.push((box_id, sid));
        }
        self.boxes.set_auto_skipped(self.auto_skipped.clone());
        self.auto_skipped_applied = self.auto_skipped.clone();
        self.auto_pending = false;
        for id in self.boxes.restyle_boxes(updates) {
            self.cache.prepared.forget_around(&self.boxes, id);
            let mut current = Some(id);
            while let Some(ancestor) = current {
                self.cache.invalidate_box(ancestor);
                current = self.boxes.get(ancestor).and_then(|node| node.parent);
            }
        }
    }

    /// Give the `auto` islands whose visibility flipped their new styles in place when only
    /// their paint skipping changed. Returns false when any flip moves layout.
    pub(super) fn restyle_auto_islands(&mut self, doc: &Document) -> bool {
        let flipped: Vec<NodeId> = self
            .auto_skipped
            .symmetric_difference(&self.auto_skipped_applied)
            .copied()
            .collect();
        let mut updates = Vec::new();
        for &node in &flipped {
            let frags: Vec<FragmentId> = self.fragments.fragments_for_node(node).to_vec();
            let mut seen: Vec<BoxId> = Vec::new();
            for frag in frags {
                let Some(box_id) = self.fragments.get(frag).map(|fragment| fragment.box_id) else {
                    continue;
                };
                if seen.contains(&box_id) {
                    continue;
                }
                seen.push(box_id);
                let Some(old) = self.boxes.style(box_id).cloned() else {
                    return false;
                };
                let Some(el) = doc.element(node) else {
                    return false;
                };
                let Some(new) = doc.with_computed_style(node, |computed| {
                    let mut style = element_box_style(doc, node, el, computed);
                    if self.auto_skipped.contains(&node) {
                        style.skip_auto_contents();
                        if let Some(size) = self.auto_sizes.get(&node).copied() {
                            style.apply_remembered_size(size);
                        }
                    }
                    style
                }) else {
                    return false;
                };
                let mut old_cmp = old.clone();
                old_cmp.flags &= !FLAG_SKIPS_CONTENTS;
                let mut new_cmp = new.clone();
                new_cmp.flags &= !FLAG_SKIPS_CONTENTS;
                if old_cmp != new_cmp {
                    return false;
                }
                if old != new {
                    let hash = new.hash64();
                    let sid = self
                        .boxes
                        .find_style_with_hash(&new, hash)
                        .unwrap_or_else(|| self.boxes.push_style_hashed(new, hash));
                    updates.push((box_id, sid));
                }
            }
        }
        self.boxes.set_auto_skipped(self.auto_skipped.clone());
        self.auto_skipped_applied = self.auto_skipped.clone();
        self.auto_pending = false;
        self.boxes.restyle_boxes(updates);
        for node in flipped {
            let skip = self.auto_skipped.contains(&node);
            let frags: Vec<FragmentId> = self.fragments.fragments_for_node(node).to_vec();
            for frag in frags {
                self.fragments.set_skips_contents(frag, skip);
            }
        }
        true
    }
}
