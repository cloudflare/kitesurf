// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The log of inline node registrations that a rollback restores.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use wave_dom::NodeId;

use super::rare::rare_hash;
use super::{Fragment, FragmentMark, FragmentPayload, FragmentTree, SlotKind, SpanArena};
use crate::FragmentId;

/// One registration of a node with the fragment that holds its text, and the fragment it took
/// the place of. The log of them lets a rollback put the lookups back as they were.
#[derive(Clone, Copy, Debug)]
pub(super) enum InlineChange {
    Line(NodeId, Option<FragmentId>),
    Extra(NodeId),
    Letter(NodeId, Option<FragmentId>),
    SplitPart(NodeId, Option<FragmentId>),
}

pub(super) fn follow(
    replaced: &FxHashMap<FragmentId, Option<FragmentId>>,
    id: FragmentId,
) -> Option<FragmentId> {
    // Most layouts never replace a fragment, so skip hashing the id then.
    if replaced.is_empty() {
        return Some(id);
    }
    let mut current = id;
    while let Some(&moved) = replaced.get(&current) {
        current = moved?;
    }
    Some(current)
}

fn restore_entry(
    entries: &mut FxHashMap<NodeId, FragmentId>,
    node: NodeId,
    before: Option<FragmentId>,
) {
    match before {
        Some(fragment) => entries.insert(node, fragment),
        None => entries.remove(&node),
    };
}

fn remove_last<A>(lists: &mut FxHashMap<NodeId, SmallVec<A>>, node: NodeId) -> Option<FragmentId>
where
    A: smallvec::Array<Item = FragmentId>,
{
    let list = lists.get_mut(&node)?;
    let removed = list.pop();
    if list.is_empty() {
        lists.remove(&node);
    }
    removed
}

/// Bytes of the undo log kept for the next mark once the last one closes.
const INLINE_LOG_KEEP: usize = 1024;

impl FragmentTree {
    pub fn register_inline_node(&mut self, node: NodeId, fragment: FragmentId) {
        let before = self.node_fragments.insert(SlotKind::Inline, node, fragment);
        if before != Some(fragment) {
            self.log_inline(InlineChange::Line(node, before));
        }
    }

    pub fn register_inline_node_extra(&mut self, node: NodeId, fragment: FragmentId) {
        let Some(&first) = self.node_fragments.get(SlotKind::Inline, &node) else {
            self.register_inline_node(node, fragment);
            return;
        };
        if first == fragment {
            return;
        }
        if self.inline_extra_seen.contains(&(node, fragment)) {
            return;
        }
        self.inline_node_extra
            .entry(node)
            .or_default()
            .push(fragment);
        self.inline_extra_seen.insert((node, fragment));
        self.log_inline(InlineChange::Extra(node));
    }

    pub fn register_letter_node(&mut self, node: NodeId, fragment: FragmentId) {
        let before = self.letter_fragments.insert(node, fragment);
        self.log_inline(InlineChange::Letter(node, before));
    }

    /// Take out the stand-ins of all text that got its lines since `before`. The lines place the
    /// same inline elements, so a read would find each of those twice.
    pub(crate) fn drop_stand_ins(&mut self, before: &FragmentMark) {
        self.drop_inline_boxes(before, Self::is_outdated_stand_in);
    }

    pub(super) fn drop_inline_boxes(
        &mut self,
        before: &FragmentMark,
        is_outdated: impl Fn(&Self, FragmentId) -> bool,
    ) {
        for index in before.inline_log..self.inline_log.len() {
            let InlineChange::Line(node, _) = self.inline_log.view()[index] else {
                continue;
            };
            let tree: &Self = self;
            let fragments = tree.fragments_for_node(node).iter().copied();
            let outdated: SmallVec<[FragmentId; 2]> =
                fragments.filter(|&id| is_outdated(tree, id)).collect();
            for id in outdated {
                self.unregister_node(Some(node), id);
                self.replaced.insert(id, None);
            }
        }
    }

    fn is_outdated_stand_in(&self, id: FragmentId) -> bool {
        let Some(owner) = self.stand_in_owner(id) else {
            return false;
        };
        let text = self.text_fragment(owner).and_then(|id| self.get(id));
        let payload = text.map(Fragment::payload);
        let is_evicted = matches!(payload, Some(FragmentPayload::EvictedInline { .. }));
        self.is_detached(owner) || !is_evicted
    }

    /// Record a part of an inline element that blocks split. A box laid out again takes the
    /// place of its older fragment.
    pub fn register_split_part(&mut self, node: NodeId, fragment: FragmentId) {
        let before = self.put_split_part(node, fragment);
        self.log_inline(InlineChange::SplitPart(node, before));
    }

    fn put_split_part(&mut self, node: NodeId, fragment: FragmentId) -> Option<FragmentId> {
        let box_of = |id: FragmentId| self.fragments.get(id.index()).map(|part| part.box_id);
        let own_box = box_of(fragment);
        let parts = self.split_parts.get(&node).map(SmallVec::as_slice);
        let older = parts
            .unwrap_or(&[])
            .iter()
            .position(|&part| box_of(part) == own_box);
        self.node_extra_nodes.insert(node.index());
        let parts = self.split_parts.entry(node).or_default();
        let Some(index) = older else {
            parts.push(fragment);
            return None;
        };
        Some(std::mem::replace(&mut parts[index], fragment))
    }

    /// Note a registration that a rollback may have to undo, while some mark can still reach it.
    fn log_inline(&mut self, change: InlineChange) {
        if self.open_marks == 0 {
            return;
        }
        self.inline_log.push_span(std::slice::from_ref(&change));
        #[cfg(test)]
        {
            self.inline_log_peak = self.inline_log_peak.max(self.inline_log.len());
        }
    }

    pub fn mark(&mut self) -> FragmentMark {
        self.open_marks = self.open_marks.saturating_add(1);
        FragmentMark {
            alloc_order: self.alloc_order.len(),
            rare: self.rare.len(),
            edges: self.edges.len(),
            lines: self.lines.len(),
            line_items: self.line_items.len(),
            glyphs: self.shaped_glyphs.len(),
            sticky: self.sticky_constraints.len(),
            grid: self.grid_infos.len(),
            columns: self.column_infos.len(),
            inline_log: self.inline_log.len(),
        }
    }

    pub(crate) fn has_sticky_since(&self, mark: FragmentMark) -> bool {
        self.sticky_constraints.len() > mark.sticky
    }

    /// Release what only a rollback needs. No mark outlives its layout, and the log has an entry
    /// for every inline element and every text of the page.
    pub(crate) fn drop_undo_log(&mut self) {
        self.inline_log = SpanArena::default();
        self.open_marks = 0;
    }

    /// Close one open mark. Once the last one closes, no rollback can reach the log, so it can go.
    pub fn release(&mut self) {
        self.open_marks = self.open_marks.saturating_sub(1);
        if self.open_marks > 0 {
            return;
        }
        self.inline_log.truncate(0);
        if self.inline_log.bytes_held() > INLINE_LOG_KEEP {
            self.inline_log.shrink_to_fit();
        }
    }

    #[cfg(test)]
    pub(crate) fn inline_log_peak(&self) -> usize {
        self.inline_log_peak
    }

    pub fn rollback(&mut self, mark: FragmentMark) {
        // Undoing each registration, and not only dropping those of freed fragments, keeps a node
        // that was laid out before the probe findable without a search through the whole tree.
        while self.inline_log.len() > mark.inline_log {
            let last = self.inline_log.len() - 1;
            let change = self.inline_log.view()[last];
            self.inline_log.truncate(last);
            self.undo_inline_change(change);
        }
        while self.alloc_order.len() > mark.alloc_order {
            if let Some(id) = self.alloc_order.pop() {
                if let Some(fragment) = self.fragments.get(id.index()) {
                    let node = fragment.node_id;
                    self.unregister_node(node, id);
                }
                self.free_fragment(id);
            }
        }
        // Trials are undone often, so this looks only at the records that go. An entry that stays
        // behind for one is harmless, as a match compares records.
        for rare in self.rare.drain(mark.rare.min(self.rare.len())..) {
            let hash = rare_hash(&rare);
            let entry = self.rare_index.get(&hash);
            if entry.is_some_and(|entry| entry.slot as usize >= mark.rare) {
                self.rare_index.remove(&hash);
            }
        }
        self.rollback_edges(mark.edges);
        self.rare_changed = self
            .rare_changed
            .filter(|&(slot, _)| (slot as usize) < mark.rare);
        self.lines.truncate(mark.lines);
        self.line_items.truncate(mark.line_items);
        self.shaped_glyphs.truncate(mark.glyphs);
        self.sticky_constraints.truncate(mark.sticky);
        self.grid_infos.truncate(mark.grid);
        self.column_infos.truncate(mark.columns);
    }

    fn undo_inline_change(&mut self, change: InlineChange) {
        match change {
            InlineChange::Line(node, before) => match before {
                Some(fragment) => {
                    self.node_fragments.insert(SlotKind::Inline, node, fragment);
                }
                None => {
                    self.node_fragments.remove(SlotKind::Inline, &node);
                }
            },
            InlineChange::Letter(node, before) => {
                restore_entry(&mut self.letter_fragments, node, before);
            }
            InlineChange::Extra(node) => {
                if let Some(id) = remove_last(&mut self.inline_node_extra, node) {
                    self.inline_extra_seen.remove(&(node, id));
                }
            }
            InlineChange::SplitPart(node, None) => {
                remove_last(&mut self.split_parts, node);
            }
            InlineChange::SplitPart(node, Some(before)) => {
                self.put_split_part(node, before);
            }
        }
    }
}
