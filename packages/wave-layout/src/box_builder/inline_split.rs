// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline elements that hold floats or blocks. A block splits its element: the text around it
//! stays in pieces of the element, and each run of blocks goes in an anonymous block between
//! them. That block carries the relative position, and geometry counts it as part of the element.

use rustc_hash::FxHashMap;
use wave_dom::NodeId;

use super::Builder;
use crate::box_tree::{
    is_inline_level_box, BoxKind, BoxNode, StyleId, BOX_FLAG_INLINE_CONTENT,
    BOX_FLAG_INLINE_DOM_DIRECT, BOX_FLAG_PIECE_CUT_END, BOX_FLAG_PIECE_CUT_START,
};
use crate::geometry::{LogicalEdges, PhysicalEdges};
use crate::style_extract::{BoxStyle, DisplayMode, FloatSide, LengthPct, LengthPctAuto, PositionKind};
use crate::BoxId;

#[derive(Default)]
pub(super) struct InlineSplitState {
    /// Pieces that show nothing, which a line box around them must not be made for.
    empty_pieces: rustc_hash::FxHashSet<BoxId>,
    block_styles: FxHashMap<StyleId, StyleId>,
}

/// The children of a split inline element that go in one box.
struct Run {
    is_block: bool,
    children: Vec<BoxId>,
}

/// Which ends of the element a piece of it has.
#[derive(Clone, Copy)]
struct Ends {
    start: bool,
    end: bool,
}

const WHOLE: Ends = Ends {
    start: true,
    end: true,
};

impl Builder<'_> {
    /// Give the boxes above `mark` to the inline element `node`, in as many boxes as they need.
    #[inline(never)]
    pub(super) fn push_inline_element(&mut self, node: NodeId, style: StyleId, mark: usize) {
        let has_float = self.child_stack[mark..]
            .iter()
            .any(|&child| self.is_float(child));
        let has_block = self.child_stack[mark..]
            .iter()
            .any(|&child| self.splits_inline(child));
        if !has_float && !has_block {
            let children: Vec<BoxId> = self.child_stack.drain(mark..).collect();
            let piece = self.alloc_piece(node, style, &children);
            self.child_stack.push(piece);
            return;
        }
        let children: Vec<BoxId> = self.child_stack.drain(mark..).collect();
        if !has_block {
            self.push_piece(node, style, children, WHOLE);
            return;
        }
        let runs = self.split_runs(children);
        let last = runs.len().saturating_sub(1);
        for (index, run) in runs.into_iter().enumerate() {
            if run.is_block {
                self.push_split_block(node, style, &run.children);
                continue;
            }
            let ends = Ends {
                start: index == 0,
                end: index == last,
            };
            let style = self.piece_style(style, ends);
            self.push_piece(node, style, run.children, ends);
        }
    }

    /// Runs of blocks and of everything else, always starting and ending with the latter.
    fn split_runs(&self, children: Vec<BoxId>) -> Vec<Run> {
        let inline_run = || Run {
            is_block: false,
            children: Vec::new(),
        };
        let mut runs = vec![inline_run()];
        for child in children {
            let is_block = self.splits_inline(child);
            let after_block = runs.last().is_some_and(|run| run.is_block);
            if after_block && self.is_collapsible_table_whitespace(child) {
                // Its line starts here, so the space would collapse away. Keep the boxes few.
                continue;
            }
            if is_block != after_block {
                runs.push(Run {
                    is_block,
                    children: Vec::new(),
                });
            }
            if let Some(run) = runs.last_mut() {
                run.children.push(child);
            }
        }
        if runs.last().is_some_and(|run| run.is_block) {
            runs.push(inline_run());
        }
        runs
    }

    /// Floats that come before any content of the element go before its box: they do not depend
    /// on a line, and the block that places them knows the margins above.
    fn push_piece(&mut self, node: NodeId, style: StyleId, children: Vec<BoxId>, ends: Ends) {
        let lead = children
            .iter()
            .position(|&child| self.has_inline_content(child))
            .unwrap_or(children.len());
        let mut kept = Vec::with_capacity(children.len());
        for (index, child) in children.into_iter().enumerate() {
            if index < lead && self.is_float(child) {
                self.child_stack.push(child);
            } else {
                kept.push(child);
            }
        }
        let piece = self.alloc_piece(node, style, &kept);
        if let Some(piece_node) = self.tree.get_mut(piece) {
            if !ends.start {
                piece_node.flags |= BOX_FLAG_PIECE_CUT_START;
            }
            if !ends.end {
                piece_node.flags |= BOX_FLAG_PIECE_CUT_END;
            }
        }
        if !self.has_inline_content(piece) || (kept.is_empty() && !(ends.start && ends.end)) {
            self.note_empty_piece(piece);
        }
        self.child_stack.push(piece);
    }

    fn note_empty_piece(&mut self, piece: BoxId) {
        let has_edges = self
            .tree
            .style(piece)
            .is_some_and(BoxStyle::has_inline_edges);
        let holds_box = self
            .tree
            .children(piece)
            .any(|child| self.box_is_oof(child) || self.is_float(child));
        if !has_edges && !holds_box {
            self.inline_split.empty_pieces.insert(piece);
        }
    }

    fn alloc_piece(&mut self, node: NodeId, style: StyleId, children: &[BoxId]) -> BoxId {
        let has_edges = self.tree.style_by_id(style).has_inline_edges();
        let is_break = self
            .doc
            .element(node)
            .is_some_and(|el| &**self.doc.tag_name(el) == "br");
        let has_content =
            is_break || has_edges || children.iter().any(|&child| self.has_inline_content(child));
        let mut piece = BoxNode::new(BoxKind::Inline, Some(node), style);
        if has_content {
            piece.flags |= BOX_FLAG_INLINE_CONTENT;
        }
        let piece = self.tree.alloc_box(piece);
        self.tree.append_children(piece, children.iter().copied());
        piece
    }

    fn push_split_block(&mut self, node: NodeId, style: StyleId, children: &[BoxId]) {
        let block_style = self.split_block_style(style);
        let block = BoxNode::new(BoxKind::AnonymousBlock, None, block_style);
        let block = self.tree.alloc_box(block);
        self.tree.set_split_block(block, node);
        self.tree.append_children(block, children.iter().copied());
        self.child_stack.push(block);
    }

    fn split_block_style(&mut self, style: StyleId) -> StyleId {
        if let Some(&cached) = self.inline_split.block_styles.get(&style) {
            return cached;
        }
        let element = self.tree.style_by_id(style);
        let mut block = BoxStyle::inherited_for_anonymous(element, DisplayMode::Block);
        if matches!(
            element.position,
            PositionKind::Relative | PositionKind::Sticky
        ) {
            block.position = element.position;
            block.set_rare(|rare| {
                rare.inset = element.inset();
                rare.z_index = element.z_index();
            });
        }
        let id = self.tree.push_style(block);
        self.inline_split.block_styles.insert(style, id);
        id
    }

    /// The element's style without the margin, border and padding on the ends a piece lacks.
    fn piece_style(&mut self, style: StyleId, ends: Ends) -> StyleId {
        let element = self.tree.style_by_id(style);
        if !element.has_inline_edges() || (ends.start && ends.end) {
            return style;
        }
        let kept = LogicalEdges {
            inline_start: f32::from(u8::from(ends.start)),
            inline_end: f32::from(u8::from(ends.end)),
            block_start: 1.0,
            block_end: 1.0,
        };
        let PhysicalEdges {
            top,
            right,
            bottom,
            left,
        } = kept.to_physical(element.writing_mode, element.direction);
        let mut piece = element.clone();
        for (side, kept) in [top, right, bottom, left].into_iter().enumerate() {
            if kept == 0.0 {
                piece.margin[side] = LengthPctAuto::Px(0.0);
                if piece.padding()[side] != LengthPct::Px(0.0) {
                    piece.rare_mut().padding[side] = LengthPct::Px(0.0);
                }
                piece.border[side] = 0.0;
            }
        }
        self.tree.push_style(piece)
    }

    /// Whether `child` puts something on the line, so that a float after it belongs there too.
    pub(super) fn has_inline_content(&self, child: BoxId) -> bool {
        let Some(node) = self.tree.get(child) else {
            return false;
        };
        let style = self.tree.style_by_id(node.style_id);
        if is_out_of_flow(style) || style.float != FloatSide::None {
            return false;
        }
        match node.kind {
            BoxKind::Text => !self.is_blank_text(child),
            BoxKind::Inline => {
                node.flags & (BOX_FLAG_INLINE_CONTENT | BOX_FLAG_INLINE_DOM_DIRECT) != 0
            }
            _ => is_inline_level_box(node.kind, style.display),
        }
    }

    fn is_blank_text(&self, id: BoxId) -> bool {
        self.is_collapsible_table_whitespace(id)
            || self
                .tree
                .get(id)
                .and_then(|node| node.node_id)
                .is_some_and(|node| self.doc.text(node).is_some_and(str::is_empty))
    }

    pub(super) fn is_float(&self, id: BoxId) -> bool {
        let Some(node) = self.tree.get(id) else {
            return false;
        };
        let style = self.tree.style_by_id(node.style_id);
        style.float != FloatSide::None && !is_out_of_flow(style)
    }

    fn splits_inline(&self, child: BoxId) -> bool {
        let Some(node) = self.tree.get(child) else {
            return true;
        };
        let style = self.tree.style_by_id(node.style_id);
        !is_out_of_flow(style)
            && style.float == FloatSide::None
            && !is_inline_level_box(node.kind, style.display)
    }

    /// Whether a line of only `run` can be left out: it holds pieces of split elements, which
    /// geometry finds without a box, and white space that collapses away.
    pub(super) fn is_empty_run(&self, run: &[BoxId]) -> bool {
        let mut has_piece = false;
        for &child in run {
            if self.is_empty_piece(child) {
                has_piece = true;
            } else if !self.is_collapsible_table_whitespace(child) {
                return false;
            }
        }
        has_piece
    }

    fn is_empty_piece(&self, id: BoxId) -> bool {
        self.inline_split.empty_pieces.contains(&id)
    }

    /// The end of the line content that starts at `start`: inline boxes, and the floats and
    /// out-of-flow boxes that follow content on the same line.
    pub(super) fn inline_run_end(&self, children: &[BoxId], start: usize) -> usize {
        let (mut end, mut has_content) = (start, false);
        while let Some(&child) = children.get(end) {
            let Some(node) = self.tree.get(child) else {
                break;
            };
            let style = self.tree.style_by_id(node.style_id);
            let is_oof = is_out_of_flow(style);
            let joins_line = is_oof || style.float != FloatSide::None;
            if joins_line {
                if !has_content {
                    break;
                }
            } else if !is_inline_level_box(node.kind, style.display) {
                break;
            } else {
                has_content |= match node.kind {
                    BoxKind::Text => !self.is_blank_text(child),
                    BoxKind::Inline => {
                        node.flags & (BOX_FLAG_INLINE_CONTENT | BOX_FLAG_INLINE_DOM_DIRECT) != 0
                    }
                    _ => true,
                };
            }
            end += 1;
        }
        end
    }
}

/// Whether the box is positioned out of flow, so that a line does not hold it.
fn is_out_of_flow(style: &BoxStyle) -> bool {
    matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
}
