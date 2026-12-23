// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Post-layout fragment rounding to a pixel or character-cell grid.

use crate::box_tree::{BoxKind, BoxTree};
use crate::fragment::{FragmentPayload, FragmentTree, LineBox, LineItem};
use crate::geometry::{PhysicalEdges, PhysicalRect};
use crate::style_extract::BorderCollapse;
use crate::FragmentId;

/// The unit layout is stored in, so edges that should meet are exactly equal.
pub(crate) const LAYOUT_UNIT: (f32, f32) = (1.0 / 64.0, 1.0 / 64.0);

/// Saved pre-rounding state so incremental cache reuse sees unrounded geometry. The fragment
/// index is the slot, because every flex item and inline image looks up its own rect.
#[derive(Debug, Default)]
pub(crate) struct RoundBackup {
    rects: Vec<Option<PhysicalRect>>,
    cells: Vec<Option<CellBackup>>,
}

#[derive(Clone, Copy, Debug)]
struct CellBackup {
    border: PhysicalEdges,
    padding: PhysicalEdges,
    payload: FragmentPayload,
}

fn save<T>(slots: &mut Vec<Option<T>>, id: FragmentId, value: T) {
    let index = id.index() as usize;
    if index >= slots.len() {
        slots.resize_with(index + 1, || None);
    }
    slots[index] = Some(value);
}

fn saved<T: Copy>(slots: &[Option<T>]) -> impl Iterator<Item = (FragmentId, T)> + '_ {
    (0u32..)
        .zip(slots)
        .filter_map(|(index, slot)| FragmentId::from_index(index).zip(*slot))
}

impl RoundBackup {
    /// Restore the previous pass's unrounded fragment geometry.
    pub(crate) fn restore(&mut self, tree: &mut FragmentTree) {
        for (id, rect) in saved(&self.rects) {
            #[cfg(test)]
            crate::fragment_visits::visit();
            if let Some(fragment) = tree.get_mut(id) {
                fragment.border_rect = rect;
            }
        }
        for (id, backup) in saved(&self.cells) {
            if let Some(fragment) = tree.get_mut(id) {
                fragment.set_payload(backup.payload);
            }
            tree.set_border(id, backup.border);
            tree.set_padding(id, backup.padding);
        }
        self.clear();
    }

    /// Drop any saved state without applying it.
    pub(crate) fn clear(&mut self) {
        self.rects.clear();
        self.cells.clear();
    }

    /// Payload before rounding to a grid of cells. That can move the lines of a fragment, and then
    /// both the old and the new ones are in use.
    pub(crate) fn payload(&self, id: FragmentId) -> Option<FragmentPayload> {
        let cell = self.cells.get(id.index() as usize)?;
        cell.map(|cell| cell.payload)
    }

    /// Follow lines that moved or went away. The next pass restores this payload, and would point
    /// the fragment at the lines of another one.
    pub(crate) fn set_payload(&mut self, id: FragmentId, payload: FragmentPayload) {
        if let Some(Some(cell)) = self.cells.get_mut(id.index() as usize) {
            cell.payload = payload;
        }
    }

    /// Drop the state of a freed fragment. Another one gets its id, and without a rect of its own
    /// the next pass would give it this one.
    pub(crate) fn forget(&mut self, id: FragmentId) {
        let index = id.index() as usize;
        if let Some(rect) = self.rects.get_mut(index) {
            *rect = None;
        }
        if let Some(cell) = self.cells.get_mut(index) {
            *cell = None;
        }
    }

    /// Unrounded border rect recorded for `id`, when present.
    pub(crate) fn unrounded_rect(&self, id: FragmentId) -> Option<PhysicalRect> {
        #[cfg(test)]
        crate::lookup_steps::record();
        self.rects.get(id.index() as usize).copied().flatten()
    }

    /// Unrounded border and padding edges recorded for `id`.
    pub(crate) fn unrounded_edges(&self, id: FragmentId) -> Option<(PhysicalEdges, PhysicalEdges)> {
        let cell = self.cells.get(id.index() as usize).copied().flatten()?;
        Some((cell.border, cell.padding))
    }
}

pub(crate) fn snap(value: f32, step: f32) -> f32 {
    if !value.is_finite() {
        return value;
    }
    (value / step).round() * step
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
    #[cfg(test)]
    crate::fragment_visits::visit();
    let fragment = tree.get(id).copied()?;
    let rect = rect_override.unwrap_or(fragment.border_rect);
    let (parent_x, parent_y, rounded_parent_x, rounded_parent_y) = parent;
    let pos = (parent_x + rect.x, parent_y + rect.y);
    let far = (pos.0 + rect.width, pos.1 + rect.height);
    let steps = cell_steps(&fragment, boxes, grid);
    let rounded_pos = (snap(pos.0, steps.0), snap(pos.1, steps.1));
    let rounded_far = (snap(far.0, steps.0), snap(far.1, steps.1));
    let new_rect = PhysicalRect {
        x: rounded_pos.0 - rounded_parent_x,
        y: rounded_pos.1 - rounded_parent_y,
        width: (rounded_far.0 - rounded_pos.0).max(0.0),
        height: (rounded_far.1 - rounded_pos.1).max(0.0),
    };
    save(&mut backup.rects, id, rect);
    if use_cell_grid {
        let border = fragment.border(tree);
        let padding = fragment.padding(tree);
        let payload = fragment.payload();
        let cell = CellBackup {
            border,
            padding,
            payload,
        };
        save(&mut backup.cells, id, cell);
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

/// Snap one fragment, and return the origins for what is in it. That stays as it is unless the
/// fragment moved.
pub(crate) fn round_box(
    tree: &mut FragmentTree,
    boxes: &BoxTree,
    backup: &mut RoundBackup,
    id: FragmentId,
    rect: PhysicalRect,
    parent: (f32, f32, f32, f32),
) -> Option<(f32, f32, f32, f32)> {
    round_fragment(
        tree,
        boxes,
        LAYOUT_UNIT,
        backup,
        id,
        Some(rect),
        parent,
        false,
    )
}

/// Snap a subtree that is new, or that moved to `rect`. What was snapped before starts from the
/// place that layout gave it, as doing it twice would add up the errors.
pub(crate) fn round_moved(
    tree: &mut FragmentTree,
    boxes: &BoxTree,
    backup: &mut RoundBackup,
    root: FragmentId,
    rect: PhysicalRect,
    parent: (f32, f32, f32, f32),
) {
    let mut stack = vec![(root, rect, parent)];
    while let Some((id, rect, parent)) = stack.pop() {
        let Some(origins) = round_box(tree, boxes, backup, id, rect, parent) else {
            continue;
        };
        let children = tree.children(id).filter_map(|child| {
            let own = tree.get(child)?.border_rect;
            let rect = backup.unrounded_rect(child).unwrap_or(own);
            Some((child, rect, origins))
        });
        stack.extend(children);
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
