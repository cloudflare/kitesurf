// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Boxes that span all columns, taken out of the boxes around them.

use crate::box_tree::{BoxKind, BoxTree};
use crate::fragment::FragmentTree;
use crate::geometry::PhysicalRect;
use crate::FragmentId;

use super::slice::{content_edge, continue_box, BlockAxis};

/// Spanning boxes taken out of their parents in one multi-column box.
const MAX_LIFTED: usize = 1024;
/// Depth limit for recursive lifting; a deeper fragment is left uncut.
const MAX_SPANNER_DEPTH: usize = 512;

/// A spanning box and the block range of its margin box in the uncut flow.
#[derive(Clone, Copy)]
pub(super) struct Spanner {
    pub(super) id: FragmentId,
    pub(super) top: f32,
    pub(super) bottom: f32,
    pub(super) margin_start: f32,
    /// Distance from the edge the lines start at.
    pub(super) inline: f32,
}

pub(super) enum Piece {
    /// A fragment and its block-start edge in the uncut flow.
    Flow(FragmentId, f32),
    Spanner(Spanner),
}

/// Cuts boxes around the spanning boxes inside them.
pub(super) struct Lifter<'a> {
    boxes: &'a BoxTree,
    axis: BlockAxis,
    lifted: usize,
    depth: usize,
}

impl<'a> Lifter<'a> {
    pub(super) fn new(boxes: &'a BoxTree, axis: BlockAxis) -> Self {
        Self {
            boxes,
            axis,
            lifted: 0,
            depth: 0,
        }
    }

    /// Append the pieces of the box `id`, whose block start is at `flow`. `edge` is where the
    /// lines of its parent start. Returns how much longer the pieces are than the box was, since
    /// a spanning box takes no room from a set height.
    pub(super) fn cut(
        &mut self,
        tree: &mut FragmentTree,
        id: FragmentId,
        flow: f32,
        edge: (f32, bool),
        out: &mut Vec<Piece>,
    ) -> f32 {
        if crate::fc::stack_is_low() || self.depth >= MAX_SPANNER_DEPTH {
            out.push(Piece::Flow(id, flow));
            return 0.0;
        }
        if let Some(spanner) = self.spanner(tree, id, flow, edge) {
            self.lifted += 1;
            out.push(Piece::Spanner(spanner));
            return 0.0;
        }
        if !self.may_hold_spanner(tree, id) {
            out.push(Piece::Flow(id, flow));
            return 0.0;
        }
        self.depth += 1;
        let grown = self.cut_around_children(tree, id, flow, out);
        self.depth -= 1;
        grown
    }

    fn spanner(
        &self,
        tree: &FragmentTree,
        id: FragmentId,
        flow: f32,
        (edge, reversed): (f32, bool),
    ) -> Option<Spanner> {
        let fragment = tree.get(id)?;
        let style = self
            .boxes
            .style_by_id(self.boxes.get(fragment.box_id)?.style_id);
        if !style.spans_columns() || self.lifted == MAX_LIFTED {
            return None;
        }
        let rect = fragment.border_rect;
        let margin = fragment
            .margin(tree)
            .to_logical(style.writing_mode, style.direction);
        let (start, size) = if self.axis.vertical {
            (rect.y, rect.height)
        } else {
            (rect.x, rect.width)
        };
        Some(Spanner {
            id,
            top: flow - margin.block_start,
            bottom: flow + self.axis.extent(rect) + margin.block_end,
            margin_start: margin.block_start,
            inline: if reversed {
                edge - start - size
            } else {
                start - edge
            },
        })
    }

    fn may_hold_spanner(&self, tree: &FragmentTree, id: FragmentId) -> bool {
        tree.get(id)
            .and_then(|fragment| self.boxes.get(fragment.box_id))
            .is_some_and(|node| {
                let style = self.boxes.style_by_id(node.style_id);
                node.kind == BoxKind::Block
                    && !style.is_fixed_cb()
                    && !crate::fc::block::establishes_bfc(style, style.is_multicol())
            })
    }

    fn cut_around_children(
        &mut self,
        tree: &mut FragmentTree,
        id: FragmentId,
        flow: f32,
        out: &mut Vec<Piece>,
    ) -> f32 {
        let Some(fragment) = tree.get(id).copied() else {
            return 0.0;
        };
        let style = self
            .boxes
            .get(fragment.box_id)
            .map(|node| self.boxes.style_by_id(node.style_id));
        let Some(style) = style else {
            return 0.0;
        };
        let rect = fragment.border_rect;
        let extent = self.axis.extent(rect);
        let edge = content_edge(
            rect,
            fragment.border(tree),
            fragment.padding(tree),
            self.axis,
            style.direction,
            style.writing_mode,
        );
        let mut pieces = Vec::new();
        let mut grown = 0.0f32;
        let children: Vec<FragmentId> = tree.children(id).collect();
        for child in children {
            let Some(child_rect) = tree.get(child).map(|child| child.border_rect) else {
                continue;
            };
            let child_flow = flow + grown + self.axis.child_offset(extent, child_rect);
            grown += self.cut(tree, child, child_flow, edge, &mut pieces);
        }
        if !pieces
            .iter()
            .any(|piece| matches!(piece, Piece::Spanner(_)))
        {
            out.push(Piece::Flow(id, flow));
            return 0.0;
        }
        let height = if self.axis.vertical {
            style.width
        } else {
            style.height
        };
        let has_height = !height.is_auto() && !height.has_percentage();
        let mut current = id;
        let mut start = flow;
        let mut group = Vec::new();
        let mut bands = 0.0f32;
        for piece in pieces {
            let spanner = match piece {
                Piece::Flow(child, child_flow) => {
                    group.push((child, child_flow));
                    continue;
                }
                Piece::Spanner(spanner) => spanner,
            };
            start = start.min(spanner.top);
            self.close(tree, current, start, spanner.top - start, &group);
            group.clear();
            out.push(Piece::Flow(current, start));
            out.push(Piece::Spanner(spanner));
            bands += spanner.bottom - spanner.top;
            start = spanner.bottom;
            let Some(rest) = continue_box(self.boxes, tree, current, rect) else {
                return 0.0;
            };
            current = rest;
        }
        if has_height {
            grown = bands;
        }
        let end = (flow + extent + grown).max(start);
        self.close(tree, current, start, end - start, &group);
        out.push(Piece::Flow(current, start));
        // Content after the box starts behind its last spanning box, however short the box is.
        end - flow - extent
    }

    /// Give a piece its block size and the children that stay in it.
    fn close(
        &self,
        tree: &mut FragmentTree,
        id: FragmentId,
        start: f32,
        extent: f32,
        children: &[(FragmentId, f32)],
    ) {
        for &(child, flow) in children {
            if let Some(child) = tree.get_mut(child) {
                self.set_block(&mut child.border_rect, flow - start, extent);
            }
        }
        if let Some(piece) = tree.get_mut(id) {
            if self.axis.vertical {
                piece.border_rect.width = extent;
            } else {
                piece.border_rect.height = extent;
            }
        }
        let ids: Vec<FragmentId> = children.iter().map(|&(id, _)| id).collect();
        tree.set_children(id, &ids);
    }

    fn set_block(&self, rect: &mut PhysicalRect, offset: f32, parent_extent: f32) {
        match (self.axis.vertical, self.axis.reversed) {
            (true, true) => rect.x = parent_extent - offset - rect.width,
            (true, false) => rect.x = offset,
            (false, _) => rect.y = offset,
        }
    }
}
