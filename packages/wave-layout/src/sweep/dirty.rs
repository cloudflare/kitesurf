// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Turns the DOM lists that a layout pass gets into dirty marks per block record.

use wave_dom::child_changes::ChildPlace;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Damage, Document, NodeId};

use super::generated::GeneratedText;
use super::record::CounterPieces;
use super::styles::Styles;
use super::walk::Records;
use crate::dirty_nodes::DirtyNodes;

/// The element's own style or the style around a box without one changed.
pub(super) const DIRTY: u8 = 1;
/// Text in the block changed.
pub(super) const TEXT: u8 = 1 << 1;
/// The child list of the block changed.
pub(super) const CHILDREN: u8 = 1 << 2;
/// A record below this one is dirty.
pub(super) const BELOW: u8 = 1 << 3;
const ANY: u8 = DIRTY | TEXT | CHILDREN;
/// Turn the CHILDREN marks off, for the negative control of the probe.
pub(super) const SKIP_CHILDREN: u8 = 1;
/// Every damage flag that style resolution removes from the style bit.
const BOX_DAMAGE: Damage = Damage::CONSTRUCT_BOX
    .union(Damage::LAYOUT)
    .union(Damage::PAINT)
    .union(Damage::COUNTERS)
    .union(Damage::SLOTS);
/// The damage flags that an emptied list never stores before style resolution.
const OTHER_BITS: Damage = Damage::CONSTRUCT_BOX
    .union(Damage::COUNTERS)
    .union(Damage::SLOTS);

/// One byte per block record, the dirty roots and the page-wide flags. Reused between edits.
#[derive(Debug, Default)]
pub struct Marks {
    pub(super) bytes: Vec<u8>,
    pub(super) roots: Vec<u32>,
    pub(super) counters: bool,
    candidates: Vec<(u32, NodeId, u32)>,
    /// Sort keys of (depth, index) that keep the deepest roots first.
    levels: Vec<u64>,
    chain: Vec<(u32, NodeId)>,
    list_parents: Vec<NodeId>,
}

impl Marks {
    pub(super) fn reset(&mut self) {
        self.bytes.clear();
        self.roots.clear();
        self.counters = false;
        self.candidates.clear();
        self.levels.clear();
        self.chain.clear();
        self.list_parents.clear();
    }

    /// The marks of one record range, with local indices and no roots.
    pub(super) fn local(&self, start: u32, end: u32) -> Marks {
        let from = (start as usize).min(self.bytes.len());
        let to = (end as usize).min(self.bytes.len());
        Marks {
            bytes: self.bytes[from..to].to_vec(),
            ..Marks::default()
        }
    }

    pub(super) fn any(&self, index: u32) -> bool {
        self.bytes
            .get(index as usize)
            .is_some_and(|byte| byte & ANY != 0)
    }

    /// The block itself or a record below it is marked.
    pub(super) fn marked(&self, index: u32) -> bool {
        self.bytes
            .get(index as usize)
            .is_some_and(|byte| byte & (ANY | BELOW) != 0)
    }

    fn mark_node(
        &mut self,
        doc: &Document,
        node: NodeId,
        mark: u8,
        index_of: &impl Fn(NodeId) -> Option<u32>,
    ) {
        self.chain.clear();
        let mut current = Some(node);
        while let Some(id) = current {
            if let Some(index) = index_of(id) {
                if self.chain.last().map(|&(seen, _)| seen) != Some(index) {
                    self.chain.push((index, id));
                }
            }
            current = flat_parent(doc, id);
        }
        let Some(&(holder, holder_node)) = self.chain.first() else {
            return;
        };
        let was_dirty = self.bytes[holder as usize] & ANY != 0;
        self.bytes[holder as usize] |= mark;
        if !was_dirty {
            let depth = self.chain.len() as u32;
            self.candidates.push((holder, holder_node, depth));
        }
        for position in 1..self.chain.len() {
            let ancestor = self.chain[position].0;
            if self.bytes[ancestor as usize] & BELOW != 0 {
                break;
            }
            self.bytes[ancestor as usize] |= BELOW;
        }
    }

    fn has_marked_ancestor(
        &self,
        doc: &Document,
        node: NodeId,
        index: u32,
        index_of: &impl Fn(NodeId) -> Option<u32>,
    ) -> bool {
        if let Some(own) = index_of(node).filter(|&own| own != index) {
            if self.any(own) {
                return true;
            }
        }
        let mut current = flat_parent(doc, node);
        while let Some(id) = current {
            if let Some(ancestor) = index_of(id) {
                if self.any(ancestor) {
                    return true;
                }
            }
            current = flat_parent(doc, id);
        }
        false
    }

    fn finish(&mut self, doc: &Document, index_of: &impl Fn(NodeId) -> Option<u32>) {
        self.roots.clear();
        self.levels.clear();
        for &(index, node, depth) in &self.candidates {
            if !self.has_marked_ancestor(doc, node, index, index_of) {
                self.levels
                    .push((u64::from(u32::MAX - depth) << 32) | u64::from(index));
            }
        }
        self.levels.sort_unstable();
        self.roots.extend(self.levels.iter().map(|&key| key as u32));
    }
}

fn mark_counters(
    doc: &Document,
    pieces: &CounterPieces,
    index_of: &impl Fn(NodeId) -> Option<u32>,
    out: &mut Marks,
) {
    if pieces.is_empty() {
        return;
    }
    let mut generated = GeneratedText::new(doc);
    for (node, before, old_text) in pieces.iter() {
        let next = generated.piece(node, before);
        let differs = match next {
            Some(new) => {
                let text = &generated.buffer()[new.start as usize..new.end as usize];
                text != old_text
            }
            None => true,
        };
        if differs {
            out.mark_node(doc, node, DIRTY, index_of);
        }
    }
}

/// Whether `node` is inside a subtree that a child edit added, so the edit builds it anew.
fn under_added(doc: &Document, node: NodeId, added: &[NodeId]) -> bool {
    if added.is_empty() {
        return false;
    }
    let mut current = Some(node);
    for _ in 0..4096 {
        let Some(id) = current else {
            return false;
        };
        if added.contains(&id) {
            return true;
        }
        current = flat_parent(doc, id);
    }
    false
}

/// Build the marks for the changes in `doc`, using the old records through `index_of`.
pub(super) fn build(
    doc: &Document,
    styles: &mut Styles<'_>,
    records: &Records,
    index_of: impl Fn(NodeId) -> Option<u32>,
    options: u8,
    emptied: Option<&[NodeId]>,
    raw_damage: Damage,
    counter_pieces: &CounterPieces,
    out: &mut Marks,
) {
    let record_count = records.blocks.len();
    out.reset();
    let changes = doc.child_changes();
    let damage = doc.damage();
    let emptied_unknown = emptied.is_none();
    let emptied = emptied.unwrap_or(&[]);
    let other_bits = raw_damage.contains(OTHER_BITS);
    let is_unknown = emptied_unknown
        || raw_damage == Damage::ALL
        || damage == Damage::ALL
        || (damage == BOX_DAMAGE && changes.is_none() && (emptied.is_empty() || other_bits))
        || (!emptied.is_empty() && other_bits);
    out.counters = changes.is_none() && !is_unknown && damage.contains(Damage::COUNTERS);
    if is_unknown {
        out.bytes.resize(record_count as usize, DIRTY);
        if record_count > 0 {
            out.roots.push(0);
        }
        return;
    }
    let dirty = DirtyNodes::of(doc);
    if !out.counters && changes.is_none() && emptied.is_empty() && dirty.nodes().is_empty() {
        return;
    }
    out.bytes.resize(record_count as usize, 0);
    let is_child_edit = changes.is_some() || !emptied.is_empty();
    let added: Vec<NodeId> = changes
        .into_iter()
        .flatten()
        .filter_map(|change| match change.place {
            ChildPlace::New(node) => Some(node),
            _ => None,
        })
        .collect();
    for &node in dirty.nodes() {
        if dirty.is_text(node) {
            if !under_added(doc, node, &added) {
                out.mark_node(doc, node, TEXT, &index_of);
            }
        } else {
            let style = doc.element(node).and_then(|element| styles.of(element));
            let changed = match (index_of(node), style) {
                (Some(index), Some(style_id)) => {
                    let hash = styles.get(style_id).hash;
                    let old = records
                        .blocks
                        .get(index)
                        .map(|block| block.key[0] as u64 | ((block.key[1] as u64) << 32));
                    old != Some(hash)
                }
                (Some(_), None) => true,
                (None, _) => !is_child_edit,
            };
            if changed {
                out.mark_node(doc, node, DIRTY, &index_of);
            }
        }
    }
    if let Some(changes) = changes {
        for change in changes {
            if !out.list_parents.contains(&change.parent) {
                out.list_parents.push(change.parent);
            }
        }
    }
    for &parent in emptied {
        out.mark_node(doc, parent, CHILDREN, &index_of);
    }
    if options & SKIP_CHILDREN == 0 {
        for position in 0..out.list_parents.len() {
            let parent = out.list_parents[position];
            out.mark_node(doc, parent, CHILDREN, &index_of);
        }
    }
    if out.counters {
        mark_counters(doc, counter_pieces, &index_of, out);
    }
    out.finish(doc, &index_of);
}
