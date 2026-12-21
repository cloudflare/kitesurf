// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Post-layout fragment rounding to a pixel or character-cell grid.

use crate::box_tree::{BoxKind, BoxTree};
use crate::fragment::{FragmentPayload, FragmentTree, LineBox, LineItem};
use crate::geometry::{PhysicalEdges, PhysicalRect};
use crate::style_extract::BorderCollapse;
use crate::FragmentId;

/// Saved pre-rounding state so incremental cache reuse sees unrounded geometry.
#[derive(Debug, Default)]
pub(crate) struct RoundBackup {
    rects: Vec<(FragmentId, PhysicalRect)>,
    cells: Vec<CellBackup>,
}

#[derive(Clone, Copy, Debug)]
struct CellBackup {
    id: FragmentId,
    border: PhysicalEdges,
    padding: PhysicalEdges,
    payload: FragmentPayload,
}

impl RoundBackup {
    /// Restore the previous pass's unrounded fragment geometry.
    pub(crate) fn restore(&mut self, tree: &mut FragmentTree) {
        for &(id, rect) in &self.rects {
            if let Some(fragment) = tree.get_mut(id) {
                fragment.border_rect = rect;
            }
        }
        for backup in &self.cells {
            if let Some(fragment) = tree.get_mut(backup.id) {
                fragment.set_payload(backup.payload);
            }
            tree.set_border(backup.id, backup.border);
            tree.set_padding(backup.id, backup.padding);
        }
        self.clear();
    }

    /// Drop any saved state without applying it.
    pub(crate) fn clear(&mut self) {
        self.rects.clear();
        self.cells.clear();
    }

    /// Unrounded border rect recorded for `id`, when present.
    pub(crate) fn unrounded_rect(&self, id: FragmentId) -> Option<PhysicalRect> {
        self.rects
            .iter()
            .rev()
            .find_map(|&(fragment, rect)| (fragment == id).then_some(rect))
    }

    /// Unrounded border and padding edges recorded for `id`.
    pub(crate) fn unrounded_edges(&self, id: FragmentId) -> Option<(PhysicalEdges, PhysicalEdges)> {
        self.cells
            .iter()
            .rev()
            .find_map(|cell| (cell.id == id).then_some((cell.border, cell.padding)))
    }
}

fn snap(value: f32, step: f32) -> f32 {
    if !value.is_finite() {
        return value;
    }
    if step <= 1.0 {
        value.round()
    } else {
        (value / step).round() * step
    }
}

fn pixel_edge(value: f32) -> f32 {
    if value.is_finite() {
        value.round()
    } else {
        value
    }
}

fn keep_hairline(rounded: f32, original: f32) -> f32 {
    if original > 0.0 {
        rounded.max(1.0)
    } else {
        0.0
    }
}

fn cell_steps(
    fragment: &crate::fragment::Fragment,
    boxes: &BoxTree,
    grid: (f32, f32),
) -> (f32, f32) {
    let (grid_x, grid_y) = grid;
    let Some(node) = boxes.get(fragment.box_id) else {
        return grid;
    };
    if node.kind != BoxKind::TableCell {
        return grid;
    }
    let style = boxes.style_by_id(node.style_id);
    if style.border_collapse != BorderCollapse::Collapse {
        return grid;
    }
    let step_x = if grid_x > 1.0 && fragment.border_rect.width < grid_x {
        1.0
    } else {
        grid_x
    };
    let step_y = if grid_y > 1.0 && fragment.border_rect.height < grid_y {
        1.0
    } else {
        grid_y
    };
    (step_x, step_y)
}

fn rounded_border(pos: f32, far: f32, start: f32, end: f32) -> (f32, f32) {
    let start_rounded = pixel_edge(pos + start) - pixel_edge(pos);
    let end_rounded = pixel_edge(far) - pixel_edge(far - end);
    (
        keep_hairline(start_rounded, start),
        keep_hairline(end_rounded, end),
    )
}

fn snapped_inset(pos: f32, far: f32, start: f32, end: f32, step: f32) -> (f32, f32) {
    let start_inset = snap(pos + start, step) - snap(pos, step);
    let end_inset = snap(far, step) - snap(far - end, step);
    (start_inset, end_inset)
}

fn shift_line_item(item: &mut LineItem, dx: f32, dy: f32) {
    match item {
        LineItem::TextRun { x, y, .. } => {
            *x += dx;
            *y += dy;
        }
        LineItem::InlineBoxDecoration { rect, .. } => {
            rect.x += dx;
            rect.y += dy;
        }
        LineItem::AtomicBox { x, y, .. } => {
            *x += dx;
            *y += dy;
        }
    }
}

fn shift_fragment_lines(tree: &mut FragmentTree, id: FragmentId, dx: f32, dy: f32) {
    if dx == 0.0 && dy == 0.0 {
        return;
    }
    let Some(fragment) = tree.get(id) else {
        return;
    };
    let FragmentPayload::LineRange { .. } = fragment.payload() else {
        return;
    };
    let lines: Vec<LineBox> = tree.lines_for(fragment).to_vec();
    if lines.is_empty() {
        return;
    }
    let mut shifted_lines = Vec::with_capacity(lines.len());
    for line in lines {
        let mut items: Vec<LineItem> = tree.line_items(&line).to_vec();
        for item in &mut items {
            shift_line_item(item, dx, dy);
        }
        let (item_start, item_len) = tree.push_line_items(&items);
        let mut shifted = line;
        shifted.rect.x += dx;
        shifted.rect.y += dy;
        shifted.item_start = item_start;
        shifted.item_len = item_len;
        shifted_lines.push(shifted);
    }
    let (start, len) = tree.push_lines(shifted_lines);
    if let Some(fragment) = tree.get_mut(id) {
        fragment.set_payload(FragmentPayload::LineRange { start, len });
    }
}

fn apply_cell_grid(
    tree: &mut FragmentTree,
    id: FragmentId,
    pos: (f32, f32),
    far: (f32, f32),
    steps: (f32, f32),
    old_border: PhysicalEdges,
    old_padding: PhysicalEdges,
) {
    let (step_x, step_y) = steps;
    let (left, right) = rounded_border(pos.0, far.0, old_border.left, old_border.right);
    let (top, bottom) = rounded_border(pos.1, far.1, old_border.top, old_border.bottom);
    let border = PhysicalEdges {
        top,
        right,
        bottom,
        left,
    };
    let (inset_left, inset_right) = snapped_inset(
        pos.0,
        far.0,
        old_border.left + old_padding.left,
        old_border.right + old_padding.right,
        step_x,
    );
    let (inset_top, inset_bottom) = snapped_inset(
        pos.1,
        far.1,
        old_border.top + old_padding.top,
        old_border.bottom + old_padding.bottom,
        step_y,
    );
    let padding = PhysicalEdges {
        top: (inset_top - border.top).max(0.0),
        right: (inset_right - border.right).max(0.0),
        bottom: (inset_bottom - border.bottom).max(0.0),
        left: (inset_left - border.left).max(0.0),
    };
    tree.set_border(id, border);
    tree.set_padding(id, padding);
    let dx = (border.left + padding.left) - (old_border.left + old_padding.left);
    let dy = (border.top + padding.top) - (old_border.top + old_padding.top);
    shift_fragment_lines(tree, id, dx, dy);
}

fn preserve_inline_axis(
    fragment: &crate::fragment::Fragment,
    boxes: &BoxTree,
    rect: PhysicalRect,
    rounded: &mut PhysicalRect,
) {
    if !fragment.is_inline_level() {
        return;
    }
    let Some(node) = boxes.get(fragment.box_id) else {
        return;
    };
    if !matches!(
        node.kind,
        BoxKind::InlineBlock | BoxKind::Flex | BoxKind::Grid | BoxKind::Table
    ) {
        return;
    }
    let style = boxes.style_by_id(node.style_id);
    // Inline-level atomic sizes come from shaping; rounding them disagrees with text runs.
    if style.writing_mode.is_vertical() {
        rounded.height = rect.height;
    } else {
        rounded.width = rect.width;
    }
}

/// An item's text keeps its fraction inside the item's rounded box, so a marker rounded on its
/// own would leave the text it touches. Only a line in a child block has a rounded baseline.
fn preserve_marker_rect(
    tree: &FragmentTree,
    boxes: &BoxTree,
    fragment: &crate::fragment::Fragment,
    rect: PhysicalRect,
    rounded: &mut PhysicalRect,
) {
    let Some(node) = boxes
        .get(fragment.box_id)
        .filter(|node| node.is_outside_marker())
    else {
        return;
    };
    let item_has_lines = fragment
        .parent
        .and_then(|item| tree.get(item))
        .is_some_and(|item| {
            matches!(
                item.payload(),
                FragmentPayload::LineRange { .. } | FragmentPayload::EvictedInline { .. }
            )
        });
    if item_has_lines {
        *rounded = rect;
    } else if boxes.style_by_id(node.style_id).writing_mode.is_vertical() {
        rounded.y = rect.y;
        rounded.height = rect.height;
    } else {
        rounded.x = rect.x;
        rounded.width = rect.width;
    }
}

#[allow(clippy::too_many_arguments)]
fn round_fragment(
    tree: &mut FragmentTree,
    boxes: &BoxTree,
    grid: (f32, f32),
    backup: &mut RoundBackup,
    id: FragmentId,
    rect_override: Option<PhysicalRect>,
    parent: (f32, f32, f32, f32),
    use_cell_grid: bool,
) -> Option<(f32, f32, f32, f32)> {
    let fragment = tree.get(id).copied()?;
    let rect = rect_override.unwrap_or(fragment.border_rect);
    let (parent_x, parent_y, rounded_parent_x, rounded_parent_y) = parent;
    let pos = (parent_x + rect.x, parent_y + rect.y);
    let far = (pos.0 + rect.width, pos.1 + rect.height);
    let steps = cell_steps(&fragment, boxes, grid);
    let rounded_pos = (snap(pos.0, steps.0), snap(pos.1, steps.1));
    let rounded_far = (snap(far.0, steps.0), snap(far.1, steps.1));
    let mut new_rect = PhysicalRect {
        x: rounded_pos.0 - rounded_parent_x,
        y: rounded_pos.1 - rounded_parent_y,
        width: (rounded_far.0 - rounded_pos.0).max(0.0),
        height: (rounded_far.1 - rounded_pos.1).max(0.0),
    };
    if !use_cell_grid {
        preserve_inline_axis(&fragment, boxes, rect, &mut new_rect);
        preserve_marker_rect(tree, boxes, &fragment, rect, &mut new_rect);
    }
    backup.rects.push((id, rect));
    if use_cell_grid {
        let border = fragment.border(tree);
        let padding = fragment.padding(tree);
        backup.cells.push(CellBackup {
            id,
            border,
            padding,
            payload: fragment.payload(),
        });
        apply_cell_grid(tree, id, pos, far, steps, border, padding);
    }
    if let Some(target) = tree.get_mut(id) {
        target.border_rect = new_rect;
    }
    Some((pos.0, pos.1, rounded_pos.0, rounded_pos.1))
}

fn push_children(
    tree: &FragmentTree,
    parent: FragmentId,
    origins: (f32, f32, f32, f32),
    stack: &mut Vec<(FragmentId, (f32, f32, f32, f32), Option<PhysicalRect>)>,
) {
    let Some(fragment) = tree.get(parent) else {
        return;
    };
    let mut child = fragment.first_child;
    while let Some(child_id) = child {
        stack.push((child_id, origins, None));
        child = tree.get(child_id).and_then(|f| f.next_sibling);
    }
}

/// Snap the fragment tree to `grid` from cumulative unrounded positions.
pub(crate) fn round_tree(
    tree: &mut FragmentTree,
    boxes: &BoxTree,
    grid: (f32, f32),
    backup: &mut RoundBackup,
) {
    let Some(root) = tree.root() else {
        return;
    };
    let use_cell_grid = grid.0 > 1.0 || grid.1 > 1.0;
    let mut stack = vec![(root, (0.0f32, 0.0f32, 0.0f32, 0.0f32), None)];
    while let Some((id, parent, rect_override)) = stack.pop() {
        let Some((pos_x, pos_y, rounded_x, rounded_y)) = round_fragment(
            tree,
            boxes,
            grid,
            backup,
            id,
            rect_override,
            parent,
            use_cell_grid,
        ) else {
            continue;
        };
        push_children(tree, id, (pos_x, pos_y, rounded_x, rounded_y), &mut stack);
    }
}

/// Snap a reshaped subtree using the parent's cumulative unrounded and rounded origins.
pub(crate) fn round_subtree(
    tree: &mut FragmentTree,
    boxes: &BoxTree,
    grid: (f32, f32),
    backup: &mut RoundBackup,
    root: FragmentId,
    root_rect: PhysicalRect,
    parent: (f32, f32, f32, f32),
) {
    let use_cell_grid = grid.0 > 1.0 || grid.1 > 1.0;
    let mut stack = vec![(root, parent, Some(root_rect))];
    while let Some((id, parent, rect_override)) = stack.pop() {
        let Some((pos_x, pos_y, rounded_x, rounded_y)) = round_fragment(
            tree,
            boxes,
            grid,
            backup,
            id,
            rect_override,
            parent,
            use_cell_grid,
        ) else {
            continue;
        };
        push_children(tree, id, (pos_x, pos_y, rounded_x, rounded_y), &mut stack);
    }
}
