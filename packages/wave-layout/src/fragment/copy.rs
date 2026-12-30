// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Copying fragments between trees, with the payloads and indexes that needs.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use wave_dom::NodeId;

use super::{
    EvictedText, Fragment, FragmentExtras, FragmentPayload, FragmentTree, LineBox, LineItem,
    SlotKind, FLAG_HAS_TRANSFORM, FLAG_OWNS_RARE, NO_RARE,
};
use crate::fc::replay::copy_pending;
use crate::sort::sort_keyed;
use crate::FragmentId;

impl FragmentTree {
    fn copy_evicted_layout(&mut self, src: &FragmentTree, src_id: FragmentId, id: FragmentId) {
        if let Some(layout) = src.evicted_layouts.get(src_id) {
            self.evicted_layouts.insert(id, layout.clone());
            self.set_evicted_shift(id, src.evicted_shift(src_id).unwrap_or_default());
            if let Some(partial) = src.partial_lines(src_id) {
                self.partial_lines.insert(id, partial);
            }
            if let Some(lines) = src.evicted_lines.get(&src_id) {
                self.evicted_lines.insert(id, lines.clone());
            }
        }
    }

    pub fn copy_subtree_from(
        &mut self,
        src: &FragmentTree,
        src_id: FragmentId,
    ) -> Option<(FragmentId, Vec<(FragmentId, FragmentId)>)> {
        let mut mapping = FragmentMapping::default();
        let root = self.copy_node_from(src, src_id, &mut mapping)?;
        self.copy_inline_extra_mappings(src, &mapping.pairs);
        for (old, new) in &mapping.pairs {
            if let Some(&gap) = src.inline_bottom_gaps.get(*old) {
                self.inline_bottom_gaps.insert(*new, gap);
            }
            let Some(record) = src.extras_of(*old) else {
                continue;
            };
            if let Some(extents) = record.ruby_extents {
                self.extras_entry(*new).ruby_extents = Some(extents);
            }
        }
        self.copy_left_behind(src, &mapping.pairs);
        Some((root, mapping.pairs))
    }

    /// Copy what each of the boxes left to those around it, so that the next layout can reuse any
    /// of them. A list that lost a fragment has no copy, and its box is laid out again.
    fn copy_left_behind(&mut self, src: &FragmentTree, mapping: &[(FragmentId, FragmentId)]) {
        if src.pending_oofs.is_empty() && src.left_floats.is_empty() {
            return;
        }
        let mut copies = FxHashMap::default();
        for &(old, new) in mapping {
            if let Some(floats) = src.left_floats.get(&old) {
                self.left_floats.insert(new, floats.clone());
            }
            let Some(pending) = src.pending_oofs.get(&old) else {
                continue;
            };
            if copies.is_empty() {
                copies.extend(mapping.iter().copied());
            }
            if let Some(pending) = copy_pending(pending, &copies) {
                self.pending_oofs.insert(new, pending);
            }
        }
    }

    /// Find what the copy of a fragment needs. Only the tree of the last pass is copied from, so
    /// one call per pass is enough and no layout has to keep the indexes up to date.
    pub(crate) fn index_for_copies(&mut self) {
        self.index_evicted_text();
        self.index_slices();
    }

    /// Columns can cut every text of a page, and a box must not look at all of those to be copied.
    /// The place of a slice in its text goes with it, as the copies have to be in the same order.
    fn index_slices(&mut self) {
        let mut slices = std::mem::take(&mut self.slices);
        slices.clear();
        for (&node, ids) in &self.inline_node_extra {
            for (place, &id) in ids.iter().enumerate() {
                if let Some(id) = self.current(id) {
                    slices.entry(id).or_default().push((place, node));
                }
            }
        }
        self.slices = slices;
    }

    fn index_evicted_text(&mut self) {
        if !self.has_evicted {
            self.evicted_text.clear();
            return;
        }
        let mut index: FxHashMap<FragmentId, EvictedText> = FxHashMap::default();
        // Until its text has lines, everything in a sticky box is linked to the box itself, and not
        // to the child that says the text is evicted.
        let evicted = |id: FragmentId| {
            let payload = self.get(self.text_fragment(id)?)?.payload();
            matches!(payload, FragmentPayload::EvictedInline { .. }).then_some(id)
        };
        let mut last_children: FxHashMap<FragmentId, Option<FragmentId>> = FxHashMap::default();
        for &id in &self.alloc_order {
            #[cfg(test)]
            crate::fragment_visits::visit();
            let Some(fragment) = self.get(id) else {
                continue;
            };
            let Some(text) = fragment.parent.and_then(evicted) else {
                continue;
            };
            if fragment.next_sibling.is_some() {
                continue;
            }
            let last_child = *last_children
                .entry(text)
                .or_insert_with(|| self.last_child_of(text).flatten());
            if last_child != Some(id) {
                index.entry(text).or_default().pieces.push(id);
            }
        }
        let nodes = self.node_fragments.iter(SlotKind::Inline);
        let parts = self.split_parts.iter();
        let parts = parts.flat_map(|(&node, parts)| parts.iter().map(move |&id| (node, id)));
        for (node, id) in nodes.chain(parts) {
            #[cfg(test)]
            crate::fragment_visits::visit();
            if let Some(text) = self.current(id).and_then(evicted) {
                index.entry(text).or_default().nodes.push(node);
            }
        }
        self.evicted_text = index;
    }

    fn copy_evicted_text(&mut self, src: &FragmentTree, src_id: FragmentId, new_id: FragmentId) {
        let Some(text) = src.evicted_text.get(&src_id) else {
            return;
        };
        for piece in text.pieces.iter().filter_map(|&id| src.get(id)) {
            let new_piece = self.push_fragment(Fragment {
                parent: Some(new_id),
                ..*piece
            });
            self.marks_above(new_piece);
        }
        for &node in &text.nodes {
            self.register_inline_node(node, new_id);
            if src.split_parts(node).contains(&src_id) {
                self.register_split_part(node, new_id);
            }
        }
    }

    fn copy_inline_extra_mappings(
        &mut self,
        src: &FragmentTree,
        mapping: &[(FragmentId, FragmentId)],
    ) {
        if src.slices.is_empty() {
            return;
        }
        let mut copies = Vec::new();
        for (old, new) in mapping {
            #[cfg(test)]
            crate::lookup_steps::record();
            let slices = src.slices.get(old).into_iter().flatten();
            copies.extend(slices.map(|&(place, node)| (place, node, *new)));
        }
        sort_keyed(&mut copies, &mut |&(place, ..)| (place, 0));
        for (_, node, new) in copies {
            self.register_inline_node_extra(node, new);
        }
    }

    fn copy_node_from(
        &mut self,
        src: &FragmentTree,
        src_id: FragmentId,
        mapping: &mut FragmentMapping,
    ) -> Option<FragmentId> {
        #[derive(Clone, Copy)]
        struct Pending {
            src_id: FragmentId,
            new_id: FragmentId,
            payload: FragmentPayload,
            split_node: Option<NodeId>,
            child: Option<FragmentId>,
            last: Option<FragmentId>,
        }
        let (root, first_child, payload, split_node) =
            self.copy_node_header(src, src_id, mapping)?;
        let mut pending: SmallVec<[Pending; 16]> = SmallVec::new();
        pending.push(Pending {
            src_id,
            new_id: root,
            payload,
            split_node,
            child: first_child,
            last: None,
        });
        while let Some(frame) = pending.last().copied() {
            let Some(child_id) = frame.child else {
                let done = pending.pop().expect("pending frame");
                self.copy_payload(src, done.src_id, done.new_id, done.payload, mapping);
                if let Some(node) = done.split_node {
                    self.register_split_block(node, done.new_id);
                }
                continue;
            };
            let next = src.get(child_id).and_then(|f| f.next_sibling);
            if let Some(parent) = pending.last_mut() {
                parent.child = next;
            }
            if let Some((new_id, first_child, payload, split_node)) =
                self.copy_node_header(src, child_id, mapping)
            {
                let last = self.append_child_after(frame.new_id, frame.last, new_id);
                if let Some(parent) = pending.last_mut() {
                    parent.last = last;
                }
                pending.push(Pending {
                    src_id: child_id,
                    new_id,
                    payload,
                    split_node,
                    child: first_child,
                    last: None,
                });
            }
        }
        Some(root)
    }

    fn copy_node_header(
        &mut self,
        src: &FragmentTree,
        src_id: FragmentId,
        mapping: &mut FragmentMapping,
    ) -> Option<(
        FragmentId,
        Option<FragmentId>,
        FragmentPayload,
        Option<NodeId>,
    )> {
        #[cfg(test)]
        crate::fragment_visits::copy();
        let source = *src.get(src_id)?;
        let rare = if source.rare_idx == NO_RARE {
            None
        } else {
            src.rare.get(source.rare_idx as usize).copied()
        };
        let payload = source.payload();
        let mut fragment = source;
        fragment.parent = None;
        fragment.next_sibling = None;
        fragment.first_child = None;
        fragment.rare_idx = NO_RARE;
        fragment.set_flag(FLAG_OWNS_RARE, false);
        fragment.set_payload(FragmentPayload::None);
        let new_id = self.push_fragment(fragment);
        if let Some(record) = src.freed_blocks.get(&src_id) {
            self.freed_blocks.insert(new_id, record.clone());
            self.freed_dirty = true;
        }
        if let Some(transform) = src.transforms.get(&src_id).copied() {
            self.transforms.insert(new_id, transform);
            self.mark_flag(new_id, FLAG_HAS_TRANSFORM, true);
        }
        if let Some(&margins) = src.collapsed_margins.get(src_id) {
            self.collapsed_margins.insert(new_id, margins);
        }
        if let Some(record) = src.extras_of(src_id) {
            let copy = FragmentExtras {
                fixed_cb: record.fixed_cb,
                perspective: record.perspective,
                field_text: record.field_text.clone(),
                anchor_link: record
                    .anchor_link
                    .and_then(|(anchor, axes)| Some((map_fragment(mapping, anchor)?, axes))),
                ..FragmentExtras::default()
            };
            self.has_perspective |= copy.perspective.is_some();
            if !copy.is_empty() {
                *self.extras_entry(new_id) = copy;
            }
        }
        let split_node = src.split_block_node(src_id);
        if let Some(&(last, _)) = mapping.pairs.last() {
            mapping.unsorted |= last >= src_id;
            mapping.sparse |= last.index() + 1 != src_id.index();
        }
        mapping.pairs.push((src_id, new_id));
        if let Some(rare) = rare {
            self.put_copied_rare(src, new_id, rare);
        }
        Some((new_id, source.first_child, payload, split_node))
    }

    fn copy_payload(
        &mut self,
        src: &FragmentTree,
        src_id: FragmentId,
        new_id: FragmentId,
        payload: FragmentPayload,
        mapping: &FragmentMapping,
    ) {
        match payload {
            FragmentPayload::None => {}
            FragmentPayload::EvictedInline { line_count } => {
                self.has_evicted = true;
                let text_count = src.get(src_id).map_or(0, Fragment::evicted_text_count);
                if let Some(f) = self.get_mut(new_id) {
                    f.set_payload(FragmentPayload::EvictedInline { line_count });
                    f.set_evicted_text_count(text_count);
                }
                self.copy_evicted_text(src, src_id, new_id);
                self.copy_evicted_layout(src, src_id, new_id);
            }
            FragmentPayload::Sticky(index) => {
                let Some(mut constraint) = src.sticky(index).copied() else {
                    return;
                };
                constraint.containing_block_fragment = constraint
                    .containing_block_fragment
                    .and_then(|id| map_fragment(mapping, id));
                constraint.scroll_container_fragment = constraint
                    .scroll_container_fragment
                    .and_then(|id| map_fragment(mapping, id));
                let new_index = self.push_sticky(constraint);
                if let Some(f) = self.get_mut(new_id) {
                    f.set_payload(FragmentPayload::Sticky(new_index));
                }
                self.copy_evicted_text(src, src_id, new_id);
                self.copy_evicted_layout(src, src_id, new_id);
            }
            FragmentPayload::Grid(index) => {
                let Some(info) = src.grid_info(index).cloned() else {
                    return;
                };
                let new_index = self.push_grid_info(info);
                if let Some(f) = self.get_mut(new_id) {
                    f.set_payload(FragmentPayload::Grid(new_index));
                }
            }
            FragmentPayload::Columns(index) => {
                let Some(info) = src.column_info(index).copied() else {
                    return;
                };
                let new_index = self.push_column_info(info);
                if let Some(f) = self.get_mut(new_id) {
                    f.set_payload(FragmentPayload::Columns(new_index));
                }
                self.copy_evicted_layout(src, src_id, new_id);
            }
            FragmentPayload::LineRange { start, len } => {
                // Atomic boxes are children of the fragment that owns their line. Pairing the
                // child lists avoids searching the whole copied subtree for each of them.
                let atoms: FxHashMap<FragmentId, FragmentId> =
                    src.children(src_id).zip(self.children(new_id)).collect();
                let lines = src.lines.get(start, len as usize);
                let mut new_lines: SmallVec<[LineBox; 4]> = SmallVec::with_capacity(lines.len());
                let mut nodes: SmallVec<[NodeId; 4]> = SmallVec::new();
                for line in lines {
                    let mut copied = *line;
                    let items = src.line_items.get(line.item_start, line.item_len as usize);
                    let mut new_items: SmallVec<[LineItem; 4]> =
                        SmallVec::with_capacity(items.len());
                    for item in items {
                        let copy = self.remap_line_item(src, item, &atoms, mapping, &mut nodes);
                        new_items.push(copy);
                    }
                    let (item_start, item_len) = self.push_line_items(&new_items);
                    copied.item_start = item_start;
                    copied.item_len = item_len;
                    new_lines.push(copied);
                }
                let (new_start, new_len) = self.push_lines(new_lines);
                if let Some(f) = self.get_mut(new_id) {
                    f.set_payload(FragmentPayload::LineRange {
                        start: new_start,
                        len: new_len,
                    });
                }
                // Only a floated letter shows DOM text in a float without a node of its own. It
                // must not replace the fragment that holds the rest of that text.
                let is_floated_letter = src
                    .get(src_id)
                    .is_some_and(|f| f.is_float() && f.node_id.is_none());
                // Every line repeats its text run and inline decorations, so keep each node once.
                let mut seen: SmallVec<[NodeId; 4]> = SmallVec::new();
                for node in nodes {
                    if seen.last() == Some(&node) || seen.contains(&node) {
                        continue;
                    }
                    seen.push(node);
                    let is_extra = src
                        .inline_node_extra
                        .get(&node)
                        .is_some_and(|list| list.iter().any(|&id| src.current(id) == Some(src_id)));
                    let is_split_part = src.split_parts(node).contains(&src_id);
                    if is_floated_letter {
                        self.register_letter_node(node, new_id);
                    } else if is_extra {
                        self.register_inline_node_extra(node, new_id);
                    } else {
                        self.register_inline_node(node, new_id);
                    }
                    if is_split_part {
                        self.register_split_part(node, new_id);
                    }
                }
            }
        }
    }

    fn remap_line_item(
        &mut self,
        src: &FragmentTree,
        item: &LineItem,
        atoms: &FxHashMap<FragmentId, FragmentId>,
        mapping: &FragmentMapping,
        nodes: &mut SmallVec<[NodeId; 4]>,
    ) -> LineItem {
        let mut item = item.clone();
        match &mut item {
            LineItem::TextRun {
                node_id,
                glyph_start,
                glyph_len,
                ..
            } => {
                if let Some(node) = *node_id {
                    nodes.push(node);
                }
                let glyphs = src.shaped_glyphs.get(*glyph_start, *glyph_len as usize);
                let (new_start, new_len) = self.push_glyphs(glyphs);
                *glyph_start = new_start;
                *glyph_len = new_len;
            }
            LineItem::InlineBoxDecoration { node_id, .. } => {
                if let Some(node) = *node_id {
                    nodes.push(node);
                }
            }
            LineItem::AtomicBox { fragment_id, .. } => {
                if let Some(node) = src.get(*fragment_id).and_then(|f| f.node_id) {
                    nodes.push(node);
                }
                let mapped = atoms.get(fragment_id).copied();
                if let Some(mapped) = mapped.or_else(|| map_fragment(mapping, *fragment_id)) {
                    *fragment_id = mapped;
                }
            }
        }
        item
    }
}

/// The pairs of one copy, with how their old ids are ordered so lookups can skip the scan.
#[derive(Default)]
struct FragmentMapping {
    pairs: Vec<(FragmentId, FragmentId)>,
    unsorted: bool,
    sparse: bool,
}

fn map_fragment(mapping: &FragmentMapping, id: FragmentId) -> Option<FragmentId> {
    let pairs = &mapping.pairs;
    if !mapping.sparse {
        let offset = id.index().checked_sub(pairs.first()?.0.index())? as usize;
        return (pairs.get(offset)?.0 == id).then_some(pairs[offset].1);
    }
    if !mapping.unsorted {
        let found = pairs.binary_search_by_key(&id, |(old, _)| *old).ok()?;
        return Some(pairs[found].1);
    }
    pairs
        .iter()
        .find(|(old, _)| *old == id)
        .map(|(_, new)| *new)
}
