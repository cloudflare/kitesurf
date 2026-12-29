// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Skipping the contents of offscreen content-visibility auto elements.

use rustc_hash::FxHashSet;

use wave_dom::{Document, NodeId};
use wave_text::TextContext;

use crate::box_builder::element_box_style;
use crate::fragment::FragmentTree;
use crate::query::ScrollState;
use crate::style_extract::FLAG_SKIPS_CONTENTS;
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
        let mut opened = FxHashSet::default();
        // A skipped box in another one is only known once that one is laid out.
        while self.open_skipped_ancestors(doc, node, &mut opened) {
            if self.sync_style_skips(doc) {
                doc.resolve_unlocked_styles();
            }
            self.auto_boxes_dirty = true;
            self.layout_pass(doc, text, true);
        }
        !opened.is_empty()
    }

    /// Mark the skipped boxes around `node` to be laid out. A box in `opened` is not marked again.
    fn open_skipped_ancestors(
        &mut self,
        doc: &Document,
        node: NodeId,
        opened: &mut FxHashSet<NodeId>,
    ) -> bool {
        if self.auto_skipped.is_empty() || !self.fragments.fragments_for_node(node).is_empty() {
            return false;
        }
        let before = opened.len();
        let mut cur = doc.links(node).and_then(|links| links.parent);
        while let Some(id) = cur {
            if self.auto_skipped.contains(&id) && self.auto_materialized.insert(id) {
                opened.insert(id);
            }
            cur = doc.links(id).and_then(|links| links.parent);
        }
        opened.len() > before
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
