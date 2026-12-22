// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Break collection and fragment slicing for multi-column layout.

use crate::box_tree::{BoxKind, BoxTree};
use crate::fragment::{FragmentInit, FragmentPayload, FragmentTree, LineBox, LineItem};
use crate::geometry::{Direction, PhysicalEdges, PhysicalRect, WritingMode};
use crate::style_extract::{BoxStyle, BreakValue, OverflowMode};
use crate::FragmentId;

use super::{EPS, MAX_COLUMNS};

#[derive(Default)]
pub(super) struct Breaks {
    pub(super) cuts: Vec<f32>,
    pub(super) forced: Vec<f32>,
    pub(super) avoid: Vec<(f32, f32)>,
    pub(super) monolithic: Vec<(f32, f32)>,
    pub(super) end: f32,
}

/// Maps physical rectangles onto a multicol container's block axis.
#[derive(Clone, Copy)]
pub(super) struct BlockAxis {
    pub(super) vertical: bool,
    /// The block-start edge is the physical right edge.
    pub(super) reversed: bool,
    /// Physical coordinate of the container content box block-start edge.
    pub(super) origin: f32,
}

impl BlockAxis {
    pub(super) fn new(mode: WritingMode, origin: f32) -> Self {
        Self {
            vertical: mode.is_vertical(),
            reversed: mode.starts_right(),
            origin,
        }
    }

    /// Block offset of `rect`'s block-start edge from the axis origin.
    pub(super) fn flow(self, rect: PhysicalRect) -> f32 {
        if self.vertical {
            if self.reversed {
                self.origin - (rect.x + rect.width)
            } else {
                rect.x - self.origin
            }
        } else {
            rect.y - self.origin
        }
    }

    pub(super) fn extent(self, rect: PhysicalRect) -> f32 {
        if self.vertical {
            rect.width
        } else {
            rect.height
        }
    }

    /// Put `rect`'s block-start edge at `flow` from the axis origin.
    pub(super) fn place(self, rect: &mut PhysicalRect, flow: f32) {
        if self.vertical {
            rect.x = if self.reversed {
                self.origin - flow - rect.width
            } else {
                self.origin + flow
            };
        } else {
            rect.y = self.origin + flow;
        }
    }

    /// Block offset of a child rectangle from its parent fragment's block-start edge.
    pub(super) fn child_offset(self, parent_extent: f32, rect: PhysicalRect) -> f32 {
        if self.vertical {
            if self.reversed {
                parent_extent - (rect.x + rect.width)
            } else {
                rect.x
            }
        } else {
            rect.y
        }
    }

    /// Move a rectangle into a continuation fragment's local block coordinates.
    pub(super) fn shift_continuation(self, rect: &mut PhysicalRect, cut: f32) {
        if self.vertical {
            if !self.reversed {
                rect.x -= cut;
            }
        } else {
            rect.y -= cut;
        }
    }
}

fn is_forced(value: BreakValue) -> bool {
    matches!(
        value,
        BreakValue::Always | BreakValue::Page | BreakValue::Column
    )
}

fn is_monolithic(kind: BoxKind, style: &BoxStyle) -> bool {
    kind == BoxKind::Replaced
        || matches!(style.overflow_x, OverflowMode::Scroll | OverflowMode::Auto)
        || matches!(style.overflow_y, OverflowMode::Scroll | OverflowMode::Auto)
}

pub(super) fn sort_breaks(breaks: &mut Breaks) {
    breaks.cuts.sort_by(f32::total_cmp);
    breaks.cuts.dedup_by(|a, b| (*a - *b).abs() < EPS);
    breaks.forced.sort_by(f32::total_cmp);
    breaks.forced.dedup_by(|a, b| (*a - *b).abs() < EPS);
}

/// Collect break opportunities in block flow coordinates relative to `origin_flow`.
pub(super) fn collect_breaks(
    boxes: &BoxTree,
    tree: &FragmentTree,
    children: &[FragmentId],
    axis: BlockAxis,
    origin_flow: f32,
    breaks: &mut Breaks,
) {
    for &child in children {
        let Some(fragment) = tree.get(child) else {
            continue;
        };
        let top = axis.flow(fragment.border_rect) - origin_flow;
        visit_breaks(boxes, tree, child, top, axis, breaks);
    }
}

fn visit_breaks(
    boxes: &BoxTree,
    tree: &FragmentTree,
    id: FragmentId,
    top: f32,
    axis: BlockAxis,
    breaks: &mut Breaks,
) {
    let Some(fragment) = tree.get(id) else {
        return;
    };
    let height = axis.extent(fragment.border_rect);
    let bottom = top + height;
    breaks.end = breaks.end.max(bottom);
    if height > EPS {
        breaks.cuts.push(top);
        breaks.cuts.push(bottom);
    }
    let node = boxes.get(fragment.box_id);
    let style = node.map(|n| boxes.style_by_id(n.style_id));
    if let Some(style) = style {
        if is_forced(style.break_before) {
            breaks.forced.push(top);
        }
        if is_forced(style.break_after) {
            breaks.forced.push(bottom);
        }
        let monolithic = node.is_some_and(|n| is_monolithic(n.kind, style)) && height > EPS;
        if monolithic {
            breaks.monolithic.push((top, bottom));
        } else if style.break_inside == BreakValue::Avoid && height > EPS {
            breaks.avoid.push((top, bottom));
        }
    }
    for line in tree.lines_for(fragment) {
        let line_top = top + axis.child_offset(height, line.rect);
        let line_bottom = line_top + axis.extent(line.rect);
        if axis.extent(line.rect) > EPS {
            breaks.cuts.push(line_top);
            breaks.cuts.push(line_bottom);
            breaks.avoid.push((line_top, line_bottom));
        }
    }
    for child in tree.children(id) {
        let Some(child_fragment) = tree.get(child) else {
            continue;
        };
        let offset = axis.child_offset(height, child_fragment.border_rect);
        visit_breaks(boxes, tree, child, top + offset, axis, breaks);
    }
}

/// Break position for a column of `height`: the column bottom, moved before any
/// break-inside:avoid box that straddles it, or split when the box starts the column.
pub(super) fn choose_cut(breaks: &Breaks, start: f32, height: f32) -> f32 {
    let end = breaks.end;
    if start >= end - EPS {
        return end;
    }
    let bottom = start + height;
    if let Some(forced) = breaks
        .forced
        .iter()
        .copied()
        .filter(|&y| y > start + EPS && y <= bottom + EPS)
        .min_by(f32::total_cmp)
    {
        return forced.min(end);
    }
    if bottom >= end - EPS {
        return end;
    }
    if let Some(&(_, b)) = breaks
        .monolithic
        .iter()
        .find(|&&(a, b)| a <= start + EPS && b > bottom + EPS)
    {
        return b.min(end);
    }
    let mut before = bottom;
    for &(a, b) in breaks.avoid.iter().chain(breaks.monolithic.iter()) {
        if a < before - EPS && b > before + EPS && a > start + EPS {
            before = before.min(a);
        }
    }
    before.min(end)
}

/// Columns a column height needs when no break-inside:avoid box is split.
pub(super) fn columns_needed_strict(breaks: &Breaks, height: f32) -> usize {
    if breaks.end <= EPS {
        return 0;
    }
    let mut start = 0.0f32;
    let mut count = 0usize;
    while start < breaks.end - EPS && count < MAX_COLUMNS {
        let bottom = start + height;
        let cut = if bottom >= breaks.end - EPS {
            breaks.end
        } else if let Some(&(a, _)) = breaks
            .avoid
            .iter()
            .chain(breaks.monolithic.iter())
            .filter(|&&(a, b)| a < bottom - EPS && b > bottom + EPS)
            .min_by(|x, y| x.0.total_cmp(&y.0))
        {
            if a <= start + EPS {
                return MAX_COLUMNS + 1;
            }
            a
        } else {
            bottom
        };
        start = cut.max(start + EPS).min(breaks.end);
        count += 1;
    }
    count
}

fn slice_edges(
    edges: PhysicalEdges,
    mode: WritingMode,
    dir: Direction,
    keep_start: bool,
    keep_end: bool,
) -> PhysicalEdges {
    let mut logical = edges.to_logical(mode, dir);
    if !keep_start {
        logical.block_start = 0.0;
    }
    if !keep_end {
        logical.block_end = 0.0;
    }
    logical.to_physical(mode, dir)
}

fn shift_item_block(item: &mut LineItem, delta: f32, axis: BlockAxis) {
    if axis.vertical {
        if axis.reversed {
            return;
        }
        match item {
            LineItem::TextRun { x, .. } => *x += delta,
            LineItem::AtomicBox { x, .. } => *x += delta,
            LineItem::InlineBoxDecoration { rect, .. } => rect.x += delta,
        }
    } else {
        match item {
            LineItem::TextRun { y, .. } => *y += delta,
            LineItem::AtomicBox { y, .. } => *y += delta,
            LineItem::InlineBoxDecoration { rect, .. } => rect.y += delta,
        }
    }
}

fn push_lines(
    tree: &mut FragmentTree,
    lines: &[(LineBox, Vec<LineItem>)],
    delta: f32,
    axis: BlockAxis,
) -> FragmentPayload {
    let mut copied_lines = Vec::with_capacity(lines.len());
    for (line, items) in lines {
        let mut items = items.clone();
        for item in &mut items {
            shift_item_block(item, delta, axis);
        }
        let (item_start, item_len) = tree.push_line_items(&items);
        let mut copied = *line;
        if axis.vertical {
            if !axis.reversed {
                copied.rect.x += delta;
            }
        } else {
            copied.rect.y += delta;
        }
        copied.item_start = item_start;
        copied.item_len = item_len;
        copied_lines.push(copied);
    }
    if copied_lines.is_empty() {
        return FragmentPayload::None;
    }
    let (start, len) = tree.push_lines(copied_lines);
    FragmentPayload::LineRange { start, len }
}

pub(super) fn count_splits(
    tree: &FragmentTree,
    frag_id: FragmentId,
    frag_flow: f32,
    cut_flow: f32,
    axis: BlockAxis,
) -> usize {
    let Some(fragment) = tree.get(frag_id) else {
        return 0;
    };
    let cut_local = cut_flow - frag_flow;
    let old_extent = axis.extent(fragment.border_rect);
    if cut_local <= EPS || cut_local >= old_extent - EPS {
        return 0;
    }
    let mut count = 1;
    for child_id in tree.children(frag_id) {
        let Some(child) = tree.get(child_id) else {
            continue;
        };
        let child_top = frag_flow + axis.child_offset(old_extent, child.border_rect);
        let child_bottom = child_top + axis.extent(child.border_rect);
        if child_bottom <= cut_flow + EPS || child_top >= cut_flow - EPS {
            continue;
        }
        count += count_splits(tree, child_id, child_top, cut_flow, axis);
    }
    count
}

/// Split `frag_id` at block flow `cut_flow`, returning the continuation fragment.
pub(super) fn split_fragment(
    boxes: &BoxTree,
    tree: &mut FragmentTree,
    frag_id: FragmentId,
    frag_flow: f32,
    cut_flow: f32,
    axis: BlockAxis,
) -> Option<FragmentId> {
    let fragment = *tree.get(frag_id)?;
    let cut_local = cut_flow - frag_flow;
    let old_extent = axis.extent(fragment.border_rect);
    if cut_local <= EPS || cut_local >= old_extent - EPS {
        return None;
    }
    let node = boxes.get(fragment.box_id);
    let style = node.map(|n| boxes.style_by_id(n.style_id));
    let mode = style.map_or(WritingMode::HorizontalTb, |s| s.writing_mode);
    let dir = style.map_or(Direction::Ltr, |s| s.direction);
    let padding = fragment.padding(tree);
    let border = fragment.border(tree);
    let margin = fragment.margin(tree);
    let top_padding = slice_edges(padding, mode, dir, true, false);
    let bottom_padding = slice_edges(padding, mode, dir, false, true);
    let top_border = slice_edges(border, mode, dir, true, false);
    let bottom_border = slice_edges(border, mode, dir, false, true);
    let top_margin = slice_edges(margin, mode, dir, true, false);
    let bottom_margin = slice_edges(margin, mode, dir, false, true);
    let lines: Vec<(LineBox, Vec<LineItem>)> = tree
        .lines_for(&fragment)
        .iter()
        .map(|line| (*line, tree.line_items(line).to_vec()))
        .collect();
    let mut top_lines = Vec::new();
    let mut bottom_lines = Vec::new();
    for (line, items) in lines {
        let line_top = axis.child_offset(old_extent, line.rect);
        let line_bottom = line_top + axis.extent(line.rect);
        if line_bottom <= cut_local + EPS {
            top_lines.push((line, items));
        } else {
            bottom_lines.push((line, items));
        }
    }
    let children: Vec<FragmentId> = tree.children(frag_id).collect();
    let mut top_children = Vec::new();
    let mut bottom_children = Vec::new();
    for child_id in children {
        let Some(child) = tree.get(child_id) else {
            continue;
        };
        let child_top = frag_flow + axis.child_offset(old_extent, child.border_rect);
        let child_bottom = child_top + axis.extent(child.border_rect);
        if child_bottom <= cut_flow + EPS {
            top_children.push(child_id);
        } else if child_top >= cut_flow - EPS {
            if let Some(child) = tree.get_mut(child_id) {
                axis.shift_continuation(&mut child.border_rect, cut_local);
            }
            bottom_children.push(child_id);
        } else {
            top_children.push(child_id);
            if let Some(continuation) =
                split_fragment(boxes, tree, child_id, child_top, cut_flow, axis)
            {
                if let Some(child) = tree.get_mut(continuation) {
                    axis.shift_continuation(&mut child.border_rect, cut_local);
                }
                bottom_children.push(continuation);
            }
        }
    }
    let bottom_rect = if axis.vertical {
        let bottom_width = old_extent - cut_local;
        if axis.reversed {
            PhysicalRect {
                x: fragment.border_rect.x,
                y: fragment.border_rect.y,
                width: bottom_width,
                height: fragment.border_rect.height,
            }
        } else {
            PhysicalRect {
                x: fragment.border_rect.x + cut_local,
                y: fragment.border_rect.y,
                width: bottom_width,
                height: fragment.border_rect.height,
            }
        }
    } else {
        PhysicalRect {
            x: fragment.border_rect.x,
            y: fragment.border_rect.y + cut_local,
            width: fragment.border_rect.width,
            height: old_extent - cut_local,
        }
    };
    let init = FragmentInit::new(fragment.box_id, fragment.node_id, bottom_rect)
        .padding(bottom_padding)
        .border(bottom_border)
        .margin(bottom_margin)
        .baselines(fragment.first_baseline(), fragment.last_baseline())
        .z_index(fragment.z_index(tree))
        .stacking_context(fragment.is_stacking_context())
        .positioned(fragment.is_positioned())
        .float(fragment.is_float())
        .clips_overflow(fragment.clips_overflow())
        .fixed_position(fragment.is_fixed_position())
        .inline_level(fragment.is_inline_level());
    let bottom_id = tree.alloc_fragment(init);
    tree.set_visibility_hidden(bottom_id, fragment.visibility_hidden());
    tree.set_pointer_events_none(bottom_id, fragment.pointer_events_none());
    tree.set_offset_root(bottom_id, fragment.offset_root());
    tree.set_is_body(bottom_id, fragment.is_body());
    tree.set_table_part(bottom_id, fragment.is_table_part());
    if let Some(transform) = tree.transform(frag_id) {
        let origin = tree.transform_origin_pct(frag_id);
        tree.set_transform(bottom_id, Some(transform), origin);
    }
    let top_payload = push_lines(tree, &top_lines, 0.0, axis);
    let bottom_payload = push_lines(tree, &bottom_lines, -cut_local, axis);
    if let Some(top) = tree.get_mut(frag_id) {
        if axis.vertical {
            if axis.reversed {
                top.border_rect.x += old_extent - cut_local;
            }
            top.border_rect.width = cut_local;
        } else {
            top.border_rect.height = cut_local;
        }
        top.set_payload(top_payload);
    }
    tree.set_padding(frag_id, top_padding);
    tree.set_border(frag_id, top_border);
    tree.set_margin(frag_id, top_margin);
    if let Some(bottom) = tree.get_mut(bottom_id) {
        bottom.set_payload(bottom_payload);
    }
    for (_, items) in &bottom_lines {
        for item in items {
            match item {
                LineItem::TextRun {
                    node_id: Some(node),
                    ..
                } => tree.register_inline_node_extra(*node, bottom_id),
                LineItem::InlineBoxDecoration {
                    node_id: Some(node),
                    ..
                } => tree.register_inline_node_extra(*node, bottom_id),
                LineItem::AtomicBox { fragment_id, .. } => {
                    if let Some(node) = tree.get(*fragment_id).and_then(|f| f.node_id) {
                        tree.register_inline_node_extra(node, bottom_id);
                    }
                }
                _ => {}
            }
        }
    }
    tree.set_children(frag_id, &top_children);
    tree.set_children(bottom_id, &bottom_children);
    Some(bottom_id)
}
