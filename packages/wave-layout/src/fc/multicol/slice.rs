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

/// Collect break opportunities in flow coordinates relative to `origin_abs`.
pub(super) fn collect_breaks(
    boxes: &BoxTree,
    tree: &FragmentTree,
    children: &[FragmentId],
    origin_abs: f32,
    breaks: &mut Breaks,
) {
    for &child in children {
        let Some(fragment) = tree.get(child) else {
            continue;
        };
        let top = fragment.border_rect.y - origin_abs;
        visit_breaks(boxes, tree, child, top, breaks);
    }
}

fn visit_breaks(
    boxes: &BoxTree,
    tree: &FragmentTree,
    id: FragmentId,
    top: f32,
    breaks: &mut Breaks,
) {
    let Some(fragment) = tree.get(id) else {
        return;
    };
    let height = fragment.border_rect.height;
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
        let line_top = top + line.rect.y;
        let line_bottom = line_top + line.rect.height;
        if line.rect.height > EPS {
            breaks.cuts.push(line_top);
            breaks.cuts.push(line_bottom);
            breaks.avoid.push((line_top, line_bottom));
        }
    }
    for child in tree.children(id) {
        let Some(child_fragment) = tree.get(child) else {
            continue;
        };
        visit_breaks(
            boxes,
            tree,
            child,
            top + child_fragment.border_rect.y,
            breaks,
        );
    }
}

fn inside_span(spans: &[(f32, f32)], y: f32) -> bool {
    spans.iter().any(|&(a, b)| y > a + EPS && y < b - EPS)
}

fn is_legal_cut(breaks: &Breaks, y: f32) -> bool {
    !inside_span(&breaks.avoid, y) && !inside_span(&breaks.monolithic, y)
}

/// Largest legal break in `(start, start + height]`, or an overflow cut when none exists.
pub(super) fn choose_cut(breaks: &Breaks, start: f32, height: f32) -> f32 {
    let end = breaks.end;
    if start >= end - EPS {
        return end;
    }
    let target = if height <= EPS {
        end
    } else {
        (start + height).min(end)
    };
    if height > EPS {
        if let Some(forced) = breaks
            .forced
            .iter()
            .copied()
            .filter(|&y| y > start + EPS && y <= target + EPS)
            .min_by(f32::total_cmp)
        {
            return forced.min(end);
        }
    }
    if target >= end - EPS {
        return end;
    }
    if is_legal_cut(breaks, target) {
        return target;
    }
    let mut best: Option<f32> = None;
    let mut consider = |y: f32| {
        if y <= start + EPS || y > target + EPS || !is_legal_cut(breaks, y) {
            return;
        }
        best = Some(best.map_or(y, |current| current.max(y)));
    };
    for &y in &breaks.cuts {
        consider(y);
    }
    for &(a, _) in breaks.avoid.iter().chain(breaks.monolithic.iter()) {
        consider(a);
    }
    if let Some(y) = best {
        return y.min(end);
    }
    if let Some(&(_, b)) = breaks
        .monolithic
        .iter()
        .find(|&&(a, b)| a <= start + EPS && b > target + EPS)
    {
        return b.min(end);
    }
    target
}

pub(super) fn columns_needed(breaks: &Breaks, height: f32) -> usize {
    if breaks.end <= EPS {
        return 0;
    }
    let mut start = 0.0f32;
    let mut count = 0usize;
    while start < breaks.end - EPS && count < MAX_COLUMNS {
        let cut = choose_cut(breaks, start, height)
            .max(start + EPS)
            .min(breaks.end);
        start = cut;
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

fn shift_item_y(item: &mut LineItem, dy: f32) {
    match item {
        LineItem::TextRun { y, .. } => *y += dy,
        LineItem::AtomicBox { y, .. } => *y += dy,
        LineItem::InlineBoxDecoration { rect, .. } => rect.y += dy,
    }
}

fn push_lines(
    tree: &mut FragmentTree,
    lines: &[(LineBox, Vec<LineItem>)],
    dy: f32,
) -> FragmentPayload {
    let mut copied_lines = Vec::with_capacity(lines.len());
    for (line, items) in lines {
        let mut items = items.clone();
        for item in &mut items {
            shift_item_y(item, dy);
        }
        let (item_start, item_len) = tree.push_line_items(&items);
        let mut copied = *line;
        copied.rect.y += dy;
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
    frag_abs_top: f32,
    cut_abs: f32,
) -> usize {
    let Some(fragment) = tree.get(frag_id) else {
        return 0;
    };
    let cut_local = cut_abs - frag_abs_top;
    let old_height = fragment.border_rect.height;
    if cut_local <= EPS || cut_local >= old_height - EPS {
        return 0;
    }
    let mut count = 1;
    for child_id in tree.children(frag_id) {
        let Some(child) = tree.get(child_id) else {
            continue;
        };
        let child_top = frag_abs_top + child.border_rect.y;
        let child_bottom = child_top + child.border_rect.height;
        if child_bottom <= cut_abs + EPS || child_top >= cut_abs - EPS {
            continue;
        }
        count += count_splits(tree, child_id, child_top, cut_abs);
    }
    count
}

/// Split `frag_id` at absolute container-box Y `cut_abs`, returning the continuation fragment.
pub(super) fn split_fragment(
    boxes: &BoxTree,
    tree: &mut FragmentTree,
    frag_id: FragmentId,
    frag_abs_top: f32,
    cut_abs: f32,
) -> Option<FragmentId> {
    let fragment = *tree.get(frag_id)?;
    let cut_local = cut_abs - frag_abs_top;
    let old_height = fragment.border_rect.height;
    if cut_local <= EPS || cut_local >= old_height - EPS {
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
        if line.rect.y + line.rect.height <= cut_local + EPS {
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
        let child_top = frag_abs_top + child.border_rect.y;
        let child_bottom = child_top + child.border_rect.height;
        if child_bottom <= cut_abs + EPS {
            top_children.push(child_id);
        } else if child_top >= cut_abs - EPS {
            if let Some(child) = tree.get_mut(child_id) {
                child.border_rect.y -= cut_local;
            }
            bottom_children.push(child_id);
        } else {
            top_children.push(child_id);
            if let Some(continuation) = split_fragment(boxes, tree, child_id, child_top, cut_abs) {
                if let Some(child) = tree.get_mut(continuation) {
                    child.border_rect.y -= cut_local;
                }
                bottom_children.push(continuation);
            }
        }
    }
    let bottom_rect = PhysicalRect {
        x: fragment.border_rect.x,
        y: fragment.border_rect.y + cut_local,
        width: fragment.border_rect.width,
        height: old_height - cut_local,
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
    let top_payload = push_lines(tree, &top_lines, 0.0);
    let bottom_payload = push_lines(tree, &bottom_lines, -cut_local);
    if let Some(top) = tree.get_mut(frag_id) {
        top.border_rect.height = cut_local;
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
