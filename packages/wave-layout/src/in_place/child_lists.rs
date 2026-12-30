// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Elements that come, go or move in a list of blocks: a message, a line of a log, a row of a feed.
//! Only the boxes in the gap that the change left are built again.

use rustc_hash::{FxHashMap, FxHashSet};
use style::selector_parser::PseudoElement;
use wave_dom::child_changes::{ChildChange, ChildPlace};
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};
use wave_text::TextContext;

use super::blocks::NewContent;
use crate::box_builder::{build_children, list_around, number_before_first, NewChildren};
use crate::box_tree::{is_inline_level_box, BoxKind};
use crate::dirty_nodes::DirtyNodes;
use crate::style_extract::{DisplayMode, FloatSide, PositionKind};
use crate::{BoxId, LayoutEngine};

/// Siblings without a block of their own that a gap can have around it. A long text with many
/// elements in it is not worth a search.
const MAX_GAP: usize = 64;

/// A restyled child is built again with all that is in it, which is only worth it for a small one.
/// A rule for the last child of a list restyles one of the old ones.
const MAX_REBUILT: usize = 256;

/// What a layout has to do, by the nodes that ask for it. A child in `rebuilt` gets new boxes, so
/// nothing in it has to be looked at.
pub(super) struct Edits<'a> {
    pub(super) texts: Vec<NodeId>,
    changes: Vec<ChildChange>,
    rebuilt: FxHashSet<NodeId>,
    doc: &'a Document,
    /// A change patched boxes without laying them out, so the rest only patch too.
    pub(super) patched: bool,
    /// Blocks that a change of this edit made. They have no fragment to be found by yet.
    made: FxHashMap<NodeId, BoxId>,
    /// A change laid out a block in place, which a later patch makes stale.
    pub(super) laid_out: bool,
}

/// Neighbors in a list of children, and what is between them. Both keep their boxes, and a missing
/// one is an end of the list.
struct Gap {
    before: Option<BoxId>,
    nodes: Vec<NodeId>,
    after: Option<BoxId>,
}

/// Collect every sibling in `first..=last` under `parent`, or return `None` if the endpoints
/// are no longer valid siblings in order so layout falls back to a full rebuild.
fn collect_run(
    doc: &Document,
    parent: NodeId,
    first: NodeId,
    last: NodeId,
    rebuilt: &mut FxHashSet<NodeId>,
) -> Option<()> {
    let is_child = |node: NodeId| doc.links(node).and_then(|l| l.parent) == Some(parent);
    if !is_child(first) || !is_child(last) {
        return None;
    }
    let mut current = Some(first);
    while let Some(node) = current {
        rebuilt.insert(node);
        if node == last {
            return Some(());
        }
        current = doc.links(node).and_then(|links| links.next_sibling);
    }
    None
}

impl<'a> Edits<'a> {
    /// Sort the dirty nodes, or return `None` if one is neither a text nor in a list of children
    /// that changed.
    pub(super) fn of(
        doc: &'a Document,
        dirty: &DirtyNodes<'_>,
        changes: &[ChildChange],
        engine: &LayoutEngine,
    ) -> Option<Self> {
        let parent_of = |node: NodeId| doc.links(node)?.parent;
        let dirty_texts: Vec<NodeId> = dirty
            .nodes()
            .iter()
            .copied()
            .filter(|&node| dirty.is_text(node))
            .collect();
        let mut live = Vec::with_capacity(changes.len());
        let mut rebuilt = FxHashSet::default();
        for &change in changes {
            if !doc.is_in_document(change.parent) {
                continue;
            }
            if keeps_text_box(doc, engine, &dirty_texts, change) {
                continue;
            }
            match change.place {
                ChildPlace::New { first, last } => {
                    collect_run(doc, change.parent, first, last, &mut rebuilt)?;
                    live.push(change);
                }
                ChildPlace::After(node) | ChildPlace::Before(node) => {
                    if parent_of(node) != Some(change.parent) {
                        return None;
                    }
                    live.push(change);
                }
            }
        }
        let lists: FxHashSet<NodeId> = live.iter().map(|change| change.parent).collect();
        let mut edits = Self {
            texts: Vec::new(),
            rebuilt,
            changes: live,
            doc,
            patched: false,
            made: FxHashMap::default(),
            laid_out: false,
        };
        // A node comes after those around it in the list. So if one of them is built again, that is
        // known here.
        for &node in dirty.nodes() {
            if edits.is_rebuilt(node) {
                continue;
            }
            if dirty.is_text(node) {
                edits.texts.push(node);
                continue;
            }
            let Some(parent) = parent_of(node) else {
                return None;
            };
            if lists.contains(&parent) {
                if !is_small(doc, node) {
                    return None;
                }
                edits.rebuilt.insert(node);
                let place = ChildPlace::New {
                    first: node,
                    last: node,
                };
                edits.changes.push(ChildChange { parent, place });
                continue;
            }
            if is_ancestor_of_text(doc, node, &dirty_texts)
                && keeps_boxes_and_style(doc, engine, node)
            {
                continue;
            }
            return None;
        }
        Some(edits)
    }

    fn is_rebuilt(&self, node: NodeId) -> bool {
        let parent = |&node: &NodeId| flat_parent(self.doc, node);
        std::iter::successors(Some(node), parent).any(|node| self.rebuilt.contains(&node))
    }

    pub(super) fn has_changes(&self) -> bool {
        !self.changes.is_empty()
    }

    /// The neighbors of a change that keep their boxes. `known` returns the box of a child that is
    /// a block, but not of one that is to be built again.
    fn gap_at(&self, place: ChildPlace, known: impl Fn(NodeId) -> Option<BoxId>) -> Option<Gap> {
        let is_rebuilt = |node: NodeId| self.rebuilt.contains(&node);
        let known = |node: NodeId| known(node).filter(|_| !is_rebuilt(node));
        let previous = |node: NodeId| self.doc.prev_sibling(node);
        let next = |node: NodeId| self.doc.links(node)?.next_sibling;
        let (first, last) = match place {
            ChildPlace::After(node) => (Some(node), next(node)),
            ChildPlace::Before(node) | ChildPlace::New { first: node, .. } => {
                (previous(node), Some(node))
            }
        };
        let (before, mut nodes) = walk(first, previous, known, is_rebuilt)?;
        nodes.reverse();
        let (after, following) = walk(last, next, known, is_rebuilt)?;
        nodes.extend(following);
        Some(Gap {
            before,
            nodes,
            after,
        })
    }
}

/// Whether a change that rebuilt a parent only because its text appeared or vanished can be
/// skipped: the text keeps a box and the parent's own box and style are unchanged.
fn keeps_text_box(
    doc: &Document,
    engine: &LayoutEngine,
    texts: &[NodeId],
    change: ChildChange,
) -> bool {
    let ChildPlace::New { first, last } = change.place else {
        return false;
    };
    let parent_is = doc.links(first).and_then(|links| links.parent) == Some(change.parent);
    if !parent_is || first != last || doc.is_layout_dirty(first) {
        return false;
    }
    let mut has_text = false;
    for text in texts
        .iter()
        .copied()
        .filter(|&text| doc.links(text).and_then(|links| links.parent) == Some(first))
    {
        has_text = true;
        let makes_box = doc
            .text(text)
            .is_some_and(|text| text.bytes().any(|byte| !byte.is_ascii_whitespace()));
        let has_box = engine
            .fragments
            .inline_fragments_for_node(text)
            .next()
            .is_some();
        let keeps_box = makes_box && has_box;
        if !keeps_box {
            return false;
        }
    }
    has_text && keeps_boxes_and_style(doc, engine, first)
}

/// Whether `node` is a parent of one of the edited texts.
fn is_ancestor_of_text(doc: &Document, node: NodeId, texts: &[NodeId]) -> bool {
    let parent = |id: &NodeId| doc.links(*id).and_then(|links| links.parent);
    texts
        .iter()
        .any(|&text| std::iter::successors(parent(&text), parent).any(|ancestor| ancestor == node))
}

/// Whether `node` has one box whose style still matches the DOM, so only its texts changed.
fn keeps_boxes_and_style(doc: &Document, engine: &LayoutEngine, node: NodeId) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    let Some(style) = doc.with_computed_style(node, |cv| {
        crate::box_builder::element_box_style(doc, node, el, cv)
    }) else {
        return false;
    };
    let &[id] = engine.fragments.fragments_for_node(node) else {
        return false;
    };
    let Some(fragment) = engine.fragments.get(id) else {
        return false;
    };
    let Some(box_node) = engine.boxes.get(fragment.box_id) else {
        return false;
    };
    box_node.node_id == Some(node) && *engine.boxes.style_by_id(box_node.style_id) == style
}

/// Go from `node` to the first one with a known box. Rebuilt siblings do not count toward
/// `MAX_GAP`, which still caps how many unchanged inline siblings a search may cross.
fn walk(
    mut node: Option<NodeId>,
    next: impl Fn(NodeId) -> Option<NodeId>,
    known: impl Fn(NodeId) -> Option<BoxId>,
    is_rebuilt: impl Fn(NodeId) -> bool,
) -> Option<(Option<BoxId>, Vec<NodeId>)> {
    let mut passed = Vec::new();
    let mut kept = 0usize;
    while let Some(id) = node {
        if let Some(known) = known(id) {
            return Some((Some(known), passed));
        }
        if !is_rebuilt(id) {
            if kept == MAX_GAP {
                return None;
            }
            kept += 1;
        }
        passed.push(id);
        node = next(id);
    }
    Some((None, passed))
}

fn is_small(doc: &Document, root: NodeId) -> bool {
    let (mut stack, mut count) = (vec![root], 0);
    while let Some(node) = stack.pop() {
        count += 1;
        if count + stack.len() > MAX_REBUILT {
            return false;
        }
        let mut child = doc.links(node).and_then(|links| links.first_child());
        while let Some(id) = child.filter(|_| stack.len() <= MAX_REBUILT) {
            stack.push(id);
            child = doc.links(id).and_then(|links| links.next_sibling);
        }
    }
    true
}

/// The children of the elements that are left out do not all go into the box of the element, one
/// after the other.
pub(crate) fn is_plain_parent(doc: &Document, node: NodeId) -> bool {
    doc.element(node).is_some_and(|element| {
        let name: &str = doc.tag_name(element);
        element.shadow_root().is_none()
            && !matches!(name, "details" | "fieldset" | "optgroup" | "select")
    })
}

fn is_hidden(doc: &Document, node: NodeId, details_opened: &FxHashSet<NodeId>) -> bool {
    let unopened = |id: &NodeId| !details_opened.contains(id);
    if crate::box_builder::closed_details_ancestors(doc, node)
        .iter()
        .any(unopened)
    {
        return true;
    }
    let parent = |&node: &NodeId| flat_parent(doc, node);
    std::iter::successors(Some(node), parent).any(|node| {
        doc.with_computed_style(node, |cv| cv.get_box().display.is_none())
            .unwrap_or(false)
    })
}

/// Whether `node` or an element around it has a `::first-letter` or `::first-line`. The first
/// letter or line can come from a child far below, and an edit can move it to another element.
fn has_pseudo_around(doc: &Document, node: NodeId) -> bool {
    let parent = |&node: &NodeId| flat_parent(doc, node);
    std::iter::successors(Some(node), parent).any(|node| {
        [PseudoElement::FirstLetter, PseudoElement::FirstLine]
            .into_iter()
            .any(|pseudo| doc.probe_pseudo_style(node, pseudo).is_some())
    })
}

impl LayoutEngine {
    /// Build and lay out what changed in lists of children. Returns false if one of them is not a
    /// plain list of blocks. The boxes can be wrong then, and all have to be built again.
    pub(super) fn lay_out_children(
        &mut self,
        text: &mut TextContext,
        edits: &mut Edits<'_>,
    ) -> bool {
        let doc = edits.doc;
        // First-line styles come from a pass, so a page with one cannot lay out in place.
        if doc.may_have_pseudo_rules(&PseudoElement::FirstLine) || self.is_full_of_dropped() {
            return false;
        }
        let has_far_rules = doc.may_have_pseudo_rules(&PseudoElement::FirstLetter);
        let mut changes = Vec::with_capacity(edits.changes.len());
        for change in std::mem::take(&mut edits.changes) {
            let is_done = matches!(
                change.place,
                ChildPlace::New { first, last }
                    if !edits.rebuilt.contains(&first) && !edits.rebuilt.contains(&last)
            );
            if is_done || is_hidden(doc, change.parent, &self.details_opened) {
                continue;
            }
            if has_far_rules && has_pseudo_around(doc, change.parent) {
                return false;
            }
            changes.push(change);
        }
        // Refuse any list that cannot stay in place before the first one lays out a block.
        for &change in &changes {
            if self.refuses_before_boxes(doc, edits, change) {
                return false;
            }
        }
        for change in changes {
            if self.lay_out_gap(text, edits, change).is_none() {
                return false;
            }
        }
        true
    }

    /// Whether a change is refused without building its boxes. The checks on the new boxes run
    /// in `lay_out_gap`, after every list here has passed.
    fn refuses_before_boxes(&self, doc: &Document, edits: &Edits<'_>, change: ChildChange) -> bool {
        let Some((block, _)) = self.block_of(doc, change.parent) else {
            return true;
        };
        let Some(gap) = edits.gap_at(change.place, |node| self.child_block(block, node)) else {
            return true;
        };
        let is_inline_dom = self
            .boxes
            .get(block)
            .is_some_and(|node| node.is_inline_dom_direct());
        is_inline_dom
            || !self.is_every_question_known(block)
            || self.boxes_in_gap(block, gap).is_none()
    }

    /// Dropped boxes and fragments keep their memory until a pass, so there must not be more of
    /// them than of the others for long.
    fn is_full_of_dropped(&self) -> bool {
        let is_much = |dropped: usize, all: usize| dropped > 1024 && dropped > all / 2;
        is_much(self.boxes.dropped_count(), self.boxes.len())
            || is_much(self.fragments.dropped_count(), self.fragments.len())
    }

    /// Whether any of the boxes or their children is an item of a list, which changes a counter.
    fn subtree_has_item(&self, ids: &[BoxId]) -> bool {
        let mut stack = ids.to_vec();
        while let Some(id) = stack.pop() {
            let is_item = self.boxes.style(id).is_some_and(|style| {
                style.display == DisplayMode::ListItem || style.is_inline_list_item()
            });
            if is_item {
                return true;
            }
            stack.extend(self.boxes.children(id));
        }
        false
    }

    fn lay_out_gap(
        &mut self,
        text: &mut TextContext,
        edits: &mut Edits<'_>,
        change: ChildChange,
    ) -> Option<()> {
        let doc = edits.doc;
        let (block, has_flow) = self.block_of(doc, change.parent)?;
        let known = |node| {
            let made = edits.made.get(&node).copied();
            made.or_else(|| self.child_block(block, node))
        };
        let gap = edits.gap_at(change.place, known)?;
        let (gap, removed) = self.boxes_in_gap(block, gap)?;
        let list = list_around(doc, change.parent);
        let own_list = list.filter(|&list| list == change.parent);
        let number = own_list.and_then(|list| self.number_before(doc, list, gap.before));
        let goes_on_in = own_list.zip(number);
        let fonts = Some(&text.fonts);
        let makes_block = |id: BoxId| {
            let Some(node) = self.boxes.get(id) else {
                return false;
            };
            let style = self.boxes.style_by_id(node.style_id);
            if matches!(style.position, PositionKind::Absolute | PositionKind::Fixed) {
                return false;
            }
            style.float != FloatSide::None || !is_inline_level_box(node.kind, style.display)
        };
        let multicol = self
            .boxes
            .get(block)
            .is_some_and(|node| self.boxes.style_by_id(node.style_id).is_multicol());
        let has_block =
            multicol || gap.before.is_some_and(makes_block) || gap.after.is_some_and(makes_block);
        let new = build_children(
            &mut self.boxes,
            doc,
            fonts,
            block,
            &gap.nodes,
            goes_on_in,
            has_block,
        )?;
        for node in &gap.nodes {
            edits.rebuilt.remove(node);
        }
        // Some elements have no box, but still count for others.
        // One that went is not known by name, so any such element is in the way.
        let changed = self.boxes.changed_by_boxes(&new.boxes);
        if new.reads_outside || self.boxes.counters().are_read(changed) {
            return None;
        }
        if removed.is_empty() && new.boxes.is_empty() {
            return Some(());
        }
        // A box that reads its inline subtree from the DOM has no boxes for these children.
        let inline_dom = self
            .boxes
            .get(block)
            .is_some_and(|node| node.is_inline_dom_direct());
        let meets_special = self.meets_ruby_or_split(block, &gap, &removed, &new.boxes)
            || self.boxes.uses_anchors();
        let is_plain = self.are_plain_blocks(&gap, &new) && !inline_dom && !meets_special;
        let is_at_end = gap.after.is_none();
        let can_patch = has_flow || self.can_patch(block, &gap, &new);
        if !is_plain || !can_patch {
            let is_new = matches!(change.place, ChildPlace::New { .. });
            let is_block = self
                .boxes
                .get(block)
                .is_some_and(|node| node.kind == BoxKind::Block);
            let has_dirty = gap.nodes.iter().any(|&node| doc.is_layout_dirty(node));
            let changes_elsewhere =
                self.counters_changed_elsewhere(&new, &removed, list, is_at_end, number);
            if !is_new || !is_block || inline_dom || meets_special || has_dirty || changes_elsewhere
            {
                return None;
            }
            self.keep_gap_boxes(edits, block, &gap, &new, &removed);
            return Some(());
        }
        if self.counters_changed_elsewhere(&new, &removed, list, is_at_end, number) {
            return None;
        }
        self.in_place_changed = true;
        self.boxes
            .replace_between(block, gap.before, gap.after, &new.boxes);
        let dropped = self.boxes.drop_boxes(&removed);
        if edits.patched || !has_flow {
            edits.patched = true;
            for &id in &new.boxes {
                let node = self.boxes.get(id).and_then(|node| node.node_id);
                if let Some(node) = node.filter(|_| self.is_block_in_flow(id)) {
                    edits.made.insert(node, id);
                }
            }
            self.drop_removed_layouts(&removed);
            return Some(());
        }
        // Waiting boxes go in front of the first layer after them. That stays the first if there is
        // one in the box before the gap.
        let has_layers = dropped.has_layers || self.boxes.may_have_layers(&new.boxes);
        let is_first = !gap.before.is_some_and(|id| self.boxes.has_layers(id));
        let content = NewContent {
            before: gap.before,
            removed,
            added: new.boxes,
            resized: None,
            is_at_end,
            changes_layers: has_layers && is_first,
        };
        if self.lay_out_block(doc, text, block, content) {
            edits.laid_out = true;
            Some(())
        } else {
            None
        }
    }

    /// Whether new children of a box without a flow get the boxes that a full build would make. In
    /// a flex or grid container that is not so for text, ordered items and generated boxes.
    fn can_patch(&self, block: BoxId, gap: &Gap, new: &NewChildren) -> bool {
        match self.boxes.get(block).map(|node| node.kind) {
            // Inline content gets anonymous blocks around it once there is a block next to it.
            Some(BoxKind::Block) => return !self.has_loose_inline(block),
            Some(BoxKind::Flex | BoxKind::Grid) => {}
            _ => return false,
        }
        let no_pseudo = gap
            .before
            .into_iter()
            .chain(gap.after)
            .all(|id| self.boxes.made_by(id).is_none());
        // Text between the elements that makes no box, such as a line break, is no item.
        let is_of_element = |&id: &BoxId| self.boxes.get(id).is_some_and(|b| b.node_id.is_some());
        let all_elements = new.boxes.iter().all(is_of_element);
        let in_flow = new.boxes.iter().all(|&id| self.is_block_in_flow(id));
        let no_order = self
            .boxes
            .children(block)
            .chain(new.boxes.iter().copied())
            .all(|id| self.boxes.style(id).is_none_or(|style| style.order() == 0));
        no_pseudo && all_elements && in_flow && no_order
    }

    /// Whether inline boxes are directly in the block. All of its content in flow is of one kind,
    /// so the first such box tells.
    fn has_loose_inline(&self, block: BoxId) -> bool {
        for id in self.boxes.children(block) {
            if self.is_block_in_flow(id) {
                return false;
            }
            let is_inline = self.boxes.get(id).is_some_and(|node| {
                let style = self.boxes.style_by_id(node.style_id);
                is_inline_level_box(node.kind, style.display)
            });
            if is_inline {
                return true;
            }
        }
        false
    }

    /// Items at the end of their list change the number of no other one. They need the number in
    /// front of them if they show their own.
    fn counters_changed_elsewhere(
        &self,
        new: &NewChildren,
        removed: &[BoxId],
        list: Option<NodeId>,
        is_at_end: bool,
        number: Option<i32>,
    ) -> bool {
        let counters = self.boxes.counters();
        let has_items = new.has_loose_items || self.subtree_has_item(removed);
        let has_numbers = new.has_loose_numbers || counters.shows_numbers(list);
        let changes_numbers = has_numbers && !(is_at_end && number.is_some());
        let dropped_counters = self.boxes.changed_by_boxes(removed);
        counters.are_read(dropped_counters)
            || (has_items && (counters.reads_items() || changes_numbers))
    }

    /// Keep the boxes a gap built when it cannot lay them out in place, so the pass does not build
    /// them again.
    fn keep_gap_boxes(
        &mut self,
        edits: &mut Edits<'_>,
        block: BoxId,
        gap: &Gap,
        new: &NewChildren,
        removed: &[BoxId],
    ) {
        self.in_place_changed = true;
        self.boxes
            .replace_between(block, gap.before, gap.after, &new.boxes);
        self.boxes.drop_boxes(removed);
        edits.patched = true;
        for &id in &new.boxes {
            let node = self.boxes.get(id).and_then(|node| node.node_id);
            if let Some(node) = node.filter(|_| self.is_block_in_flow(id)) {
                edits.made.insert(node, id);
            }
        }
        self.drop_removed_layouts(removed);
    }

    /// Drop the layouts and fragments of boxes that a patched child list removed. The pass that
    /// follows lays their block out again.
    fn drop_removed_layouts(&mut self, removed: &[BoxId]) {
        for &box_id in removed {
            let Some(id) = self.cache.last_fragment(box_id) else {
                self.cache.invalidate_box(box_id);
                continue;
            };
            let own = self.fragments.get(id).map(|fragment| fragment.box_id);
            let boxes = self.fragments.boxes_in(id);
            for other in boxes.into_iter().chain(own) {
                self.cache.invalidate_box(other);
                self.cache.prepared.forget(other);
            }
            self.fragments.drop_subtree(id);
            self.cache.invalidate_box(box_id);
            self.cache.prepared.forget(box_id);
        }
    }

    /// The number that new items of a list go on from, if it shows any. Only an item in front of
    /// the gap has one noted, and other elements there can have items in them.
    fn number_before(&self, doc: &Document, list: NodeId, before: Option<BoxId>) -> Option<i32> {
        let counters = self.boxes.counters();
        if !counters.shows_numbers(Some(list)) {
            return None;
        }
        let first = number_before_first(doc, list)?;
        let Some(before) = before else {
            return Some(first);
        };
        counters.number_after(self.boxes.get(before)?.node_id?)
    }

    /// The box of an element with nothing but blocks in it, if that can be laid out in place. The
    /// bool is whether the box kept a flow, which a block with floats or a flex container has not.
    fn block_of(&self, doc: &Document, node: NodeId) -> Option<(BoxId, bool)> {
        let &[id] = self.fragments.fragments_for_node(node) else {
            return None;
        };
        let has_flow = self.fragments.flow(id).is_some();
        let box_id = self.fragments.get(id)?.box_id;
        let is_own = self.boxes.get(box_id)?.node_id == Some(node);
        (is_own && is_plain_parent(doc, node)).then_some((box_id, has_flow))
    }

    /// The box of a child that text beside it can never be in one line with. Everything on the
    /// other side of such a box keeps its boxes.
    fn child_block(&self, block: BoxId, node: NodeId) -> Option<BoxId> {
        let &[id] = self.fragments.fragments_for_node(node) else {
            return None;
        };
        let box_id = self.fragments.get(id)?.box_id;
        let own = self.boxes.get(box_id)?;
        let is_child = own.node_id == Some(node) && own.parent == Some(block);
        (is_child && self.is_block_in_flow(box_id)).then_some(box_id)
    }

    pub(crate) fn is_block_in_flow(&self, id: BoxId) -> bool {
        self.boxes.get(id).is_some_and(|node| {
            let style = self.boxes.style_by_id(node.style_id);
            !is_inline_level_box(node.kind, style.display)
                && style.float == FloatSide::None
                && !matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
        })
    }

    /// The boxes between two neighbors. Generated ones are at the ends of the list and stay there,
    /// so they are the neighbors if no child is.
    fn boxes_in_gap(&self, block: BoxId, mut gap: Gap) -> Option<(Gap, Vec<BoxId>)> {
        let next_of = |id: BoxId| self.boxes.get(id).and_then(|node| node.next_sibling);
        let first = || self.boxes.get(block).and_then(|node| node.first_child);
        let mut next = gap.before.map_or_else(first, next_of);
        let mut removed = Vec::new();
        while let Some(id) = next.filter(|_| next != gap.after) {
            next = next_of(id);
            match self.boxes.made_by(id) {
                Some(PseudoElement::After) if gap.after.is_none() => {
                    gap.after = Some(id);
                    return Some((gap, removed));
                }
                Some(PseudoElement::Before) if gap.before.is_none() && removed.is_empty() => {
                    gap.before = Some(id);
                }
                None if self.boxes.is_made_of_nodes(id) => removed.push(id),
                _ => return None,
            }
        }
        (next == gap.after).then_some((gap, removed))
    }

    /// Whether the block still is a list of blocks. Without any in it, it would lay out lines, and
    /// that is another kind of layout.
    fn are_plain_blocks(&self, gap: &Gap, new: &NewChildren) -> bool {
        let is_known = |&id: &BoxId| {
            self.boxes.is_made_of_nodes(id)
                && (self.is_block_in_flow(id) || self.is_waiting_box(id))
        };
        let is_block_of_element = |id: BoxId| {
            let node = self.boxes.get(id).and_then(|node| node.node_id);
            node.is_some() && self.is_block_in_flow(id)
        };
        let neighbors = gap.before.into_iter().chain(gap.after);
        let has_block = neighbors
            .chain(new.boxes.iter().copied())
            .any(is_block_of_element);
        has_block && new.boxes.iter().all(is_known)
    }

    /// Whether the change meets ruby or a split inline, which a layout in place cannot lay out
    /// again: around the block, directly in it, in a box that comes or goes, or in the box after
    /// the gap, as ruby there takes space from what is above it. Those deeper in others stay.
    fn meets_ruby_or_split(
        &self,
        block: BoxId,
        gap: &Gap,
        removed: &[BoxId],
        added: &[BoxId],
    ) -> bool {
        if !self.boxes.has_ruby() && !self.boxes.has_split_inlines() {
            return false;
        }
        let is_special = |id: BoxId| {
            let Some(node) = self.boxes.get(id) else {
                return false;
            };
            let is_ruby = node.kind == BoxKind::Ruby
                || self.boxes.style(id).is_some_and(|style| {
                    style.display.is_ruby_part() || style.display == DisplayMode::BlockRuby
                });
            let is_split = self.boxes.split_block_node(id).is_some()
                || node
                    .node_id
                    .is_some_and(|node| self.boxes.is_split_inline(node));
            is_ruby || is_split
        };
        let has_special = |id: BoxId| self.boxes.subtree_has_ruby_or_split(id);
        let is_piece = |id: BoxId| {
            let node = self.boxes.get(id);
            let is_anonymous = node.is_some_and(|node| node.kind == BoxKind::AnonymousBlock);
            is_special(id) || (is_anonymous && has_special(id))
        };
        self.boxes_around(block).any(is_special)
            || removed.iter().chain(added).any(|&id| has_special(id))
            || self.boxes.children(block).any(is_piece)
            || (self.boxes.has_ruby() && gap.after.is_some_and(has_special))
    }
}
