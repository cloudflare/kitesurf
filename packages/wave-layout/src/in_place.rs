// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Edits of text that change nothing that a container read of its box: its layout on the page, its
//! trial layouts and its intrinsic sizes. A pass would do the same as before for all other boxes.

mod blocks;
mod child_lists;
pub(crate) use child_lists::is_plain_parent;
mod waiting;

use rustc_hash::FxHashMap;
use wave_dom::child_changes::ChildChange;
use wave_dom::{Document, NodeId};
use wave_text::TextContext;

use crate::box_tree::{BoxKind, BoxNode};
use crate::context::ConstraintSpace;
use crate::dirty_nodes::DirtyNodes;
use crate::fc::measure_cache::Question;
use crate::fragment::{Fragment, FragmentMark, Look};
use crate::geometry::{PhysicalRect, WritingMode};
use crate::round_grid;
use crate::style_extract::{AlignValue, BoxStyle, DisplayMode, FloatSide, LengthPctAuto, PositionKind};
use crate::{BoxId, FragmentId, LayoutEngine};
use blocks::NewContent;
use child_lists::Edits;

/// A script that changes more texts than this mostly changes the size of one of them, and then the
/// layouts of all the others were for nothing.
const MAX_TEXTS: usize = 64;

/// What an attempt to lay out the changes of a pass in place came to.
pub(crate) enum InPlaceOutcome {
    /// Everything was laid out in place and the fragments are current.
    Done,
    /// Boxes were patched, so a pass is needed, but the boxes must not be built again.
    Patched,
    /// Nothing more can be done in place; a pass may have to build boxes.
    Refused,
}

/// A text that is on the page, with the space that its container gave it and what the container has
/// read of the layout in it.
struct PlacedText {
    id: FragmentId,
    fragment: Fragment,
    rect: PhysicalRect,
    space: ConstraintSpace,
    look: Look,
}

impl LayoutEngine {
    /// Lay out the dirty texts and the changed lists of children, and nothing else. Returns false
    /// if the page needs a pass, which then does all of it again, as everything is still dirty.
    pub(crate) fn lay_out_in_place(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        dirty: &DirtyNodes<'_>,
        changes: &[ChildChange],
    ) -> InPlaceOutcome {
        self.in_place_changed = false;
        if self.fragments.has_freed_blocks() && self.edits_touch_freed(doc, changes) {
            return InPlaceOutcome::Refused;
        }
        let is_plain_page =
            self.round_grid.is_none() && !self.boxes.uses_anchors() && !doc.has_unplaced_change();
        if !is_plain_page {
            return InPlaceOutcome::Refused;
        }
        let Some(mut edits) = Edits::of(doc, dirty, changes, self) else {
            return InPlaceOutcome::Refused;
        };
        let mut freed: Vec<BoxId> = Vec::new();
        if self.fragments.has_freed_blocks() {
            let mut texts = Vec::with_capacity(edits.texts.len());
            for &node in &edits.texts {
                let Some(block) = self.freed_ancestor(doc, node) else {
                    texts.push(node);
                    continue;
                };
                let Some(box_id) = self.fragments.get(block).map(|fragment| fragment.box_id) else {
                    return InPlaceOutcome::Refused;
                };
                if !freed.contains(&box_id) {
                    freed.push(box_id);
                }
            }
            edits.texts = texts;
        }
        let has_texts = !edits.texts.is_empty() || !freed.is_empty();
        if edits.texts.len() + freed.len() > MAX_TEXTS || !(has_texts || edits.has_changes()) {
            return InPlaceOutcome::Refused;
        }
        let has_ruby_or_split = self.boxes.has_ruby() || self.boxes.has_split_inlines();
        if has_ruby_or_split && !self.texts_are_plain(doc, &edits.texts) {
            return InPlaceOutcome::Refused;
        }
        // Every edit leaves the lines of the old text behind, and without a pass nothing else drops
        // them.
        self.evict_far_text();
        let outcome = if !self.lay_out_children(text, &mut edits) {
            InPlaceOutcome::Refused
        } else if edits.patched {
            if edits.laid_out {
                InPlaceOutcome::Refused
            } else {
                InPlaceOutcome::Patched
            }
        } else {
            let is_done = freed
                .iter()
                .all(|&box_id| self.lay_out_block(doc, text, box_id, NewContent::default()))
                && {
                    let texts = self.find_texts(doc, &edits.texts);
                    texts.is_some_and(|texts| {
                        let mut texts = texts.into_iter();
                        texts.all(|id| self.lay_out_text(doc, text, id))
                    })
                };
            if is_done {
                InPlaceOutcome::Done
            } else {
                InPlaceOutcome::Refused
            }
        };
        // The records of blocks that this laid out again are about the old text.
        self.fragments.thawed_blocks.clear();
        self.cache.prepared.end_pass();
        if !matches!(outcome, InPlaceOutcome::Done) {
            return outcome;
        }
        self.fragments.drop_undo_log();
        self.cache_hits = 0;
        self.cache_misses = 0;
        self.in_place_changed = false;
        InPlaceOutcome::Done
    }

    /// Whether the blocks that lay out the dirty texts hold no ruby or split inline, which the
    /// layout of a text alone cannot reproduce.
    fn texts_are_plain(&self, doc: &Document, texts: &[NodeId]) -> bool {
        texts.iter().all(|&node| {
            let node = doc
                .replaced_texts()
                .find_map(|(old, new)| (new == node).then_some(old))
                .unwrap_or(node);
            let mut fragments = self.fragments.inline_fragments_for_node(node);
            let (Some(id), None) = (fragments.next(), fragments.next()) else {
                return false;
            };
            let Some(box_id) = self.fragments.get(id).map(|fragment| fragment.box_id) else {
                return false;
            };
            self.containing_block(box_id)
                .is_some_and(|block| !self.boxes.subtree_has_ruby_or_split(block))
        })
    }

    /// The nearest box around `id` that lays out inline content.
    fn containing_block(&self, id: BoxId) -> Option<BoxId> {
        self.boxes_around(id).find(|&id| {
            self.boxes.get(id).is_some_and(|node| {
                !matches!(node.kind, BoxKind::Inline | BoxKind::Text | BoxKind::Ruby)
            })
        })
    }

    /// The fragments with the dirty texts, or `None` if one is not in a single fragment. A text
    /// that took the place of another one is where that was, which no lookup may find any more.
    fn find_texts(&mut self, doc: &Document, texts: &[NodeId]) -> Option<Vec<FragmentId>> {
        let replaced = doc.replaced_texts().map(|(old, new)| (new, old));
        let replaced: FxHashMap<NodeId, NodeId> = replaced.collect();
        let mut found = Vec::new();
        for node in texts {
            let node = replaced.get(node).unwrap_or(node);
            let mut fragments = self.fragments.inline_fragments_for_node(*node);
            let (Some(id), None) = (fragments.next(), fragments.next()) else {
                return None;
            };
            if !found.contains(&id) {
                found.push(id);
            }
        }
        for old in replaced.values() {
            self.fragments.forget_inline_node(*old);
        }
        Some(found)
    }

    fn lay_out_text(&mut self, doc: &Document, text: &mut TextContext, id: FragmentId) -> bool {
        let Some(old) = self.placed_text(id) else {
            return false;
        };
        let box_id = old.fragment.box_id;
        // A new layout has other fragments for the boxes in the text, and an offset would stay with
        // the old one.
        if !self.is_every_question_known(box_id) || self.around_scrolled().contains(&id) {
            return false;
        }
        self.cache.prepared.forget(box_id);
        let before = self.fragments.mark();
        let (new, is_complete) = self.lay_out_alone(doc, text, box_id, &old.space);
        let is_same = is_complete && self.looks_the_same(&old, new);
        if is_complete && !is_same {
            let resized = self.resize_text(doc, text, &old, new, &before);
            self.fragments.release();
            return resized;
        }
        let is_same = is_same
            && self.passes_the_same_trials(doc, text, box_id)
            && self.has_the_same_sizes(doc, text, box_id);
        if !is_same {
            self.fragments.rollback(before);
            self.fragments.release();
            return false;
        }
        self.forget_layouts_in(id);
        self.fragments.swap_text(id, new, &before);
        self.fragments.release();
        self.forget_replaced_layouts(id);
        self.round_content(&old);
        true
    }

    fn forget_layouts_in(&mut self, id: FragmentId) {
        for box_id in self.fragments.boxes_in(id) {
            self.cache.forget_layout(box_id);
        }
    }

    /// Put in a text that gives its box another size, and lay out the blocks around it. The caller
    /// of a text in anything but a block would have to place the text itself.
    fn resize_text(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        old: &PlacedText,
        new: FragmentId,
        before: &FragmentMark,
    ) -> bool {
        let box_id = old.fragment.box_id;
        let around = old.fragment.parent;
        let around = around.filter(|&id| self.fragments.flow(id).is_some());
        let around = around.and_then(|id| self.fragments.get(id));
        let block = around.map(|fragment| fragment.box_id);
        let block = block.filter(|&id| self.placing_box(box_id) == Some(id));
        let size = self.fragments.get(new).map(Fragment::border_size);
        let (Some(block), Some(size), false) = (block, size, old.fragment.has_moved_content())
        else {
            self.fragments.rollback(*before);
            return false;
        };
        let rect = PhysicalRect {
            width: size.width,
            height: size.height,
            ..old.rect
        };
        self.forget_layouts_in(old.id);
        self.fragments.resize_text(old.id, new, rect, before);
        self.cache.resize_layout(box_id, size.width, size.height);
        self.forget_replaced_layouts(old.id);
        let origin = self.origin_around(old.id);
        let (tree, backup) = (&mut self.fragments, &mut self.round_backup);
        round_grid::round_moved(tree, &self.boxes, backup, old.id, rect, origin);
        let content = NewContent {
            resized: Some(box_id),
            is_at_end: self.is_last_child(block, box_id),
            ..NewContent::default()
        };
        self.lay_out_block(doc, text, block, content)
    }

    /// The text of a fragment, if it is still where the last layout put it. It has lines afterwards
    /// if it has some now, wherever it is.
    fn placed_text(&self, id: FragmentId) -> Option<PlacedText> {
        let fragment = *self.fragments.get(id)?;
        let layout = self.fragments.evicted_layout(id)?;
        // A container can stretch the box after it was laid out. What it read of the box before is
        // the size in the cache. Text that a read laid out has none: if its box was stretched, the
        // new text looks different and the page is laid out.
        let mut look = self.fragments.look_of(id)?;
        if let Some(entry) = self.cache.layout_of(fragment.box_id, id) {
            look = look.with_size(entry.width, entry.height);
        }
        let is_cut = layout.space.fragmentainer_block_size.is_some();
        let has_lost_shift =
            fragment.has_moved_content() && self.fragments.evicted_shift(id).is_none();
        if is_cut || has_lost_shift || !look.has_lines {
            return None;
        }
        Some(PlacedText {
            id,
            fragment,
            rect: self.round_backup.unrounded_rect(&self.fragments, id)?,
            space: space_with_rows(&layout.space, look.keeps_lines),
            look,
        })
    }

    /// Whether everything that was read of the boxes from `id` up is noted. Columns cut the lines
    /// of a text, a subgrid lines up what is in it, and vertical text is measured by its height.
    fn is_every_question_known(&self, id: BoxId) -> bool {
        self.boxes_around(id).all(|id| {
            let Some(node) = self.boxes.get(id) else {
                return false;
            };
            let style = self.boxes.style_by_id(node.style_id);
            can_note_questions(node)
                && !style.is_multicol()
                && style.writing_mode == WritingMode::HorizontalTb
                && !self.boxes.is_subgrid(id)
                && !self.cache.measures.has_lost_requests(id)
        })
    }

    fn boxes_around(&self, id: BoxId) -> impl Iterator<Item = BoxId> + '_ {
        let parent = |&id: &BoxId| self.boxes.get(id)?.parent;
        std::iter::successors(Some(id), parent)
    }

    fn looks_the_same(&self, old: &PlacedText, new: FragmentId) -> bool {
        let tree = &self.fragments;
        let box_id = old.fragment.box_id;
        let kind = self.boxes.get(box_id).map(|node| node.kind);
        // A cell moves its content by how high that is, whatever the height of the cell. Boxes in
        // the text can be higher than its lines.
        let is_same_cell = kind != Some(BoxKind::TableCell)
            || (tree.lines_end(old.id) == tree.lines_end(new)
                && tree.children(old.id).next().is_none());
        // The marker of an item around the text goes where the first line starts.
        // Text without lines has none that it could read.
        let is_in_item = self.boxes_around(box_id).skip(1).any(|id| {
            let style = self.boxes.style(id);
            style.is_some_and(|style| style.display == DisplayMode::ListItem)
        });
        let is_same_start =
            !is_in_item || tree.first_line_start(old.id) == tree.first_line_start(new);
        tree.look_of(new) == Some(old.look) && is_same_cell && is_same_start
    }

    /// Do the trial layouts again that containers made of the text. They kept no fragment of them,
    /// but the size of a container can come from one.
    fn passes_the_same_trials(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        id: BoxId,
    ) -> bool {
        self.cache.measures.requests_of(id).iter().all(|request| {
            let Question::Layout(look) = &request.question else {
                return true;
            };
            let space = space_with_rows(&request.space, look.keeps_lines);
            let mark = self.fragments.mark();
            let (new, is_complete) = self.lay_out_alone(doc, text, id, &space);
            let new = self.fragments.look_of(new);
            self.fragments.rollback(mark);
            self.fragments.release();
            is_complete && new == Some(**look)
        })
    }

    /// Whether the intrinsic sizes that were read are still the same. If those of the text are not,
    /// blocks around it can still come to the same ones, as they are as wide as their widest child.
    fn has_the_same_sizes(&mut self, doc: &Document, text: &mut TextContext, id: BoxId) -> bool {
        let mut measured = id;
        loop {
            match self.measure_again(doc, text, measured) {
                Some(true) => return true,
                None => return false,
                Some(false) => {}
            }
            let Some(parent) = self.boxes.get(measured).and_then(|node| node.parent) else {
                return true;
            };
            if !self.is_read_only_to_measure(doc, measured, parent) {
                return false;
            }
            measured = parent;
        }
    }

    /// Measure a box for everyone who did before, and tell whether all results are the same. `None`
    /// if an old one is gone, or all of them: a box without a layout has other notes by now.
    fn measure_again(&mut self, doc: &Document, text: &mut TextContext, id: BoxId) -> Option<bool> {
        self.cache.last_fragment(id)?;
        let mut is_same = true;
        for request in self.cache.measures.requests_of(id) {
            let (hash, is_cell) = match request.question {
                Question::Sizes(hash) => (hash, false),
                Question::CellSizes(hash) => (hash, true),
                Question::Layout(_) => continue,
            };
            let old = self.cache.measures.take_intrinsic(id, hash)?;
            let new = self.rerun(doc, text, |ctx| {
                if is_cell {
                    ctx.measure_cell(id, &request.space)
                } else {
                    ctx.measure_intrinsic(id, &request.space)
                }
            });
            is_same &= old == new;
        }
        Some(is_same)
    }

    /// Whether the intrinsic sizes of `child` only go into those of `parent`. The layout of a block
    /// takes no notice of them if the child is as wide as the block or its style say.
    fn is_read_only_to_measure(&self, doc: &Document, child: BoxId, parent: BoxId) -> bool {
        let (Some(child), Some(parent)) = (self.boxes.get(child), self.boxes.get(parent)) else {
            return false;
        };
        parent.kind.is_block_container()
            && !has_legend(doc, parent)
            && is_stretched(self.boxes.style_by_id(parent.style_id).justify_items())
            && fills_its_container(child, self.boxes.style_by_id(child.style_id))
    }

    /// Text that got its lines back is in other fragments than those that the cached layouts name.
    /// Such a layout still has the old text, and no dirty node tells about it later.
    fn forget_replaced_layouts(&mut self, id: FragmentId) {
        let mut current = Some(id);
        while let Some(id) = current {
            let Some(fragment) = self.fragments.get(id) else {
                return;
            };
            current = fragment.parent;
            if self.cache.layout_of(fragment.box_id, id).is_none() {
                self.cache.forget_layout(fragment.box_id);
            }
        }
    }

    /// Round what is in the text. The box itself keeps its rect, because adding up the rounded
    /// rects around it can be off by a bit from what a pass has.
    fn round_content(&mut self, text: &PlacedText) {
        if self.fragments.children(text.id).next().is_none() {
            return;
        }
        let parent = text.fragment.parent;
        let origin = parent.map_or((0.0, 0.0, 0.0, 0.0), |id| self.cumulative_origins(id));
        let (tree, backup) = (&mut self.fragments, &mut self.round_backup);
        let unit = round_grid::LAYOUT_UNIT;
        round_grid::round_subtree(tree, &self.boxes, unit, backup, text.id, text.rect, origin);
        if let Some(fragment) = tree.get_mut(text.id) {
            fragment.border_rect = text.fragment.border_rect;
        }
        backup.save_rect(tree, text.id, text.rect);
    }
}

/// The space for a text that is to have lines or not, wherever it is.
/// Whether it has them can change how far it reaches out of its box.
fn space_with_rows(space: &ConstraintSpace, keeps_lines: bool) -> ConstraintSpace {
    let first = if keeps_lines { f32::MIN } else { f32::MAX };
    ConstraintSpace {
        keep_inline_band: (first, f32::MAX),
        ..space.clone()
    }
}

/// Whether layouts and measurements of the box go through the places that note them. A cell without
/// an element can be laid out as a copy, which is gone with its notes afterwards.
fn can_note_questions(node: &BoxNode) -> bool {
    match node.kind {
        BoxKind::TableCell => node.node_id.is_some(),
        BoxKind::Inline
        | BoxKind::Text
        | BoxKind::Ruby
        | BoxKind::Replaced
        | BoxKind::TableColumn
        | BoxKind::TableColumnGroup => false,
        _ => true,
    }
}

/// Whether the box is a block in the flow that is as wide as its container or its style says. Every
/// other box can get a width from the text in it, without a note of its own.
fn fills_its_container(node: &BoxNode, style: &BoxStyle) -> bool {
    let is_outer = |width: LengthPctAuto| !width.is_intrinsic_size();
    let is_in_flow = style.float == FloatSide::None
        && matches!(
            style.position,
            PositionKind::Static | PositionKind::Relative | PositionKind::Sticky
        );
    matches!(node.kind, BoxKind::Block | BoxKind::AnonymousBlock)
        && is_in_flow
        && style.aspect_ratio().is_none()
        && [style.width, style.min_width(), style.max_width()]
            .into_iter()
            .all(is_outer)
        && !crate::fc::keyword_limits::has_block_limits(style)
        && is_stretched(style.justify_self())
}

fn is_stretched(justify: AlignValue) -> bool {
    matches!(
        justify,
        AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch
    )
}

/// A fieldset gives its legend the width of its text, although that is a block. It lays it out in a
/// way of its own.
fn has_legend(doc: &Document, node: &BoxNode) -> bool {
    let element = node.node_id.and_then(|node| doc.element(node));
    element.is_some_and(|element| &**doc.tag_name(element) == "fieldset")
}
