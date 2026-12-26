// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Turns the DOM lists that a layout pass gets into dirty marks per block record.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use wave_dom::child_changes::{ChildChange, ChildPlace};
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Damage, Document, NodeId};

use super::generated::GeneratedText;
use super::record::CounterPieces;
use super::styles::Styles;
use super::walk::Records;
use crate::dirty_nodes::DirtyNodes;
use crate::sort::sort_keyed;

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
    /// Every record is marked, as a restyle of the whole page marks them. `candidates` is empty.
    spread: bool,
    /// The records with a mark, each once, deepest first. A mark never moves off this list.
    candidates: Vec<(u32, NodeId, u32)>,
    chain: Vec<(u32, NodeId)>,
    list_parents: Vec<NodeId>,
    /// Records whose byte was nonzero, so a reused buffer clears only them.
    touched: Vec<u32>,
}

impl Marks {
    pub(super) fn reset(&mut self) {
        if self.spread {
            self.bytes.fill(0);
        } else {
            for &index in &self.touched {
                if let Some(byte) = self.bytes.get_mut(index as usize) {
                    *byte = 0;
                }
            }
        }
        self.touched.clear();
        self.roots.clear();
        self.counters = false;
        self.spread = false;
        self.candidates.clear();
        self.chain.clear();
        self.list_parents.clear();
    }

    /// Whether the marks cover every record, so `bytes` holds them all.
    pub(super) fn spread(&self) -> bool {
        self.spread
    }

    /// The records that carry a mark, each once. Empty on a local slice of marks, which holds
    /// only `bytes`, and when `spread` is set.
    pub(super) fn marked_records(&self) -> impl Iterator<Item = (u32, u8)> + '_ {
        self.candidates
            .iter()
            .filter_map(|&(index, _, _)| self.bytes.get(index as usize).map(|&byte| (index, byte)))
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
        let Some(slot) = self.bytes.get_mut(holder as usize) else {
            return;
        };
        let was_dirty = *slot & ANY != 0;
        if *slot == 0 {
            self.touched.push(holder);
        }
        *slot |= mark;
        if !was_dirty {
            let depth = self.chain.len() as u32;
            self.candidates.push((holder, holder_node, depth));
        }
        for position in 1..self.chain.len() {
            let ancestor = self.chain[position].0;
            let Some(slot) = self.bytes.get_mut(ancestor as usize) else {
                break;
            };
            if *slot & BELOW != 0 {
                break;
            }
            if *slot == 0 {
                self.touched.push(ancestor);
            }
            *slot |= BELOW;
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
        // Deepest first, then by record, so a root always comes before the roots below it.
        sort_keyed(&mut self.candidates, &mut |candidate| {
            ((u32::MAX - candidate.2) as usize, candidate.0 as usize)
        });
        for at in 0..self.candidates.len() {
            let (index, node, _) = self.candidates[at];
            if !self.has_marked_ancestor(doc, node, index, index_of) {
                self.roots.push(index);
            }
        }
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

/// Add `node` and every ancestor the marks walk up through to the nodes an edit names.
fn add_chain(doc: &Document, node: NodeId, found: &mut FxHashMap<NodeId, Option<u32>>) {
    let mut current = Some(node);
    for _ in 0..4096 {
        let Some(id) = current else {
            return;
        };
        if found.contains_key(&id) {
            return;
        }
        found.insert(id, None);
        current = flat_parent(doc, id);
    }
}

/// The record of every node this edit can name, found in one pass over the live records, so a
/// deep element does not scan them once per ancestor. A node without a record stays `None`.
fn resolve_nodes(
    doc: &Document,
    records: &Records,
    dirty: &DirtyNodes<'_>,
    changes: Option<&[ChildChange]>,
    emptied: &[NodeId],
    counters: bool,
    pieces: &CounterPieces,
) -> FxHashMap<NodeId, Option<u32>> {
    let mut found: FxHashMap<NodeId, Option<u32>> = FxHashMap::default();
    for &node in dirty.nodes() {
        add_chain(doc, node, &mut found);
    }
    for change in changes.into_iter().flatten() {
        add_chain(doc, change.parent, &mut found);
    }
    for &node in emptied {
        add_chain(doc, node, &mut found);
    }
    if counters {
        for (node, _, _) in pieces.iter() {
            add_chain(doc, node, &mut found);
        }
    }
    if found.is_empty() {
        return found;
    }
    if records.nodes_ready {
        for (node, slot) in found.iter_mut() {
            if slot.is_none() {
                *slot = records.node_of(*node);
            }
        }
        return found;
    }
    for (index, block) in records.blocks.live() {
        if let Some(slot) = found.get_mut(&block.node) {
            if slot.is_none() {
                *slot = Some(index);
            }
        }
    }
    found
}

/// The record of `node`, from the resolved nodes or the caller's lookup.
fn record_of(
    found: &FxHashMap<NodeId, Option<u32>>,
    lookup: &impl Fn(NodeId) -> Option<u32>,
    node: NodeId,
) -> Option<u32> {
    match found.get(&node) {
        Some(&index) => index,
        None => lookup(node),
    }
}

/// Build the marks for the changes in `doc`, using the old records through `lookup`.
pub(super) fn build(
    doc: &Document,
    styles: &mut Styles<'_>,
    records: &Records,
    lookup: impl Fn(NodeId) -> Option<u32>,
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
        out.bytes.clear();
        out.bytes.resize(record_count as usize, DIRTY);
        out.spread = true;
        if record_count > 0 {
            out.roots.push(0);
        }
        return;
    }
    let dirty = DirtyNodes::of(doc);
    if !out.counters && changes.is_none() && emptied.is_empty() && dirty.nodes().is_empty() {
        out.bytes.clear();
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
    let bulk = dirty.nodes().len() > 4 || changes.is_some() || !emptied.is_empty() || out.counters;
    let mut found = if bulk {
        resolve_nodes(
            doc,
            records,
            &dirty,
            changes,
            emptied,
            out.counters,
            counter_pieces,
        )
    } else {
        FxHashMap::default()
    };
    // Decide what to mark first, so an edit that changes nothing scans the records once.
    let mut pending: SmallVec<[(NodeId, u8); 8]> = SmallVec::new();
    for &node in dirty.nodes() {
        if dirty.is_text(node) {
            if !under_added(doc, node, &added) {
                pending.push((node, TEXT));
            }
        } else {
            let style = doc.element(node).and_then(|element| styles.of(element));
            let changed = match (record_of(&found, &lookup, node), style) {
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
                pending.push((node, DIRTY));
            }
        }
    }
    if !pending.is_empty() && found.is_empty() {
        found = resolve_nodes(
            doc,
            records,
            &dirty,
            changes,
            emptied,
            out.counters,
            counter_pieces,
        );
    }
    let index_of = |node: NodeId| -> Option<u32> { record_of(&found, &lookup, node) };
    for &(node, mark) in &pending {
        out.mark_node(doc, node, mark, &index_of);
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
