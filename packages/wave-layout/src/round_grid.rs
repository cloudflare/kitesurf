// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Post-layout fragment rounding to a pixel or character-cell grid.

use rustc_hash::FxHashMap;

use crate::box_tree::{BoxKind, BoxTree};
use crate::fragment::{FragmentPayload, FragmentTree, LineBox, LineItem};
use crate::geometry::{round_away, PhysicalEdges, PhysicalRect};
use crate::style_extract::BorderCollapse;
use crate::FragmentId;

/// The unit layout is stored in, so edges that should meet are exactly equal.
pub(crate) const LAYOUT_UNIT: (f32, f32) = (1.0 / 64.0, 1.0 / 64.0);

/// Words per growth block of the id bitset.
const BLOCK_WORDS: usize = 8;

/// Differing rects kept as a packed list; beyond this many a dense slot table pays off.
const SPARSE_RECTS: usize = 32;

/// A bit per fragment id, sized to the ids given out so far.
#[derive(Debug, Default)]
struct IdBits {
    words: Vec<u64>,
}

impl IdBits {
    fn ensure(&mut self, slots: usize) {
        let needed = slots.div_ceil(64);
        if self.words.len() < needed {
            let target = needed.div_ceil(BLOCK_WORDS) * BLOCK_WORDS;
            self.words.reserve_exact(target - self.words.len());
            self.words.resize(target, 0);
        }
    }

    fn contains(&self, index: u32) -> bool {
        let word = index as usize / 64;
        self.words
            .get(word)
            .is_some_and(|bits| bits & (1u64 << (index % 64)) != 0)
    }

    fn set(&mut self, index: u32) {
        let word = index as usize / 64;
        if self.words.len() <= word {
            self.ensure((word + 1) * 64);
        }
        self.words[word] |= 1u64 << (index % 64);
    }

    fn clear_bit(&mut self, index: u32) {
        let word = index as usize / 64;
        if let Some(bits) = self.words.get_mut(word) {
            *bits &= !(1u64 << (index % 64));
        }
    }

    fn clear(&mut self) {
        self.words.clear();
    }

    /// One more than the highest id that was rounded, or zero when none was.
    fn last_set(&self) -> usize {
        for (at, &word) in self.words.iter().enumerate().rev() {
            if word != 0 {
                return at * 64 + 64 - word.leading_zeros() as usize;
            }
        }
        0
    }

    fn trim_to(&mut self, slots: usize) {
        let needed = slots.div_ceil(64);
        if self.words.len() > needed + needed / 2 + 2 {
            self.words.truncate(needed);
            self.words.shrink_to_fit();
        }
    }
}

fn same_bits(a: PhysicalRect, b: PhysicalRect) -> bool {
    a.x.to_bits() == b.x.to_bits()
        && a.y.to_bits() == b.y.to_bits()
        && a.width.to_bits() == b.width.to_bits()
        && a.height.to_bits() == b.height.to_bits()
}

/// Saved pre-rounding state so incremental cache reuse sees unrounded geometry. The fragment
/// index is the slot, because every flex item and inline image looks up its own rect.
#[derive(Debug, Default)]
pub(crate) struct RoundBackup {
    /// Ids that were rounded in the last pass. A freed id has no bit, so it gives `None`.
    present: IdBits,
    /// One more than the slot in `rects` for ids whose unrounded rect differs, or zero.
    /// Empty while `ids` is short enough to search, and grown on demand.
    slots: Vec<u32>,
    /// Unrounded rects of the differing ids, packed in slot order.
    rects: Vec<PhysicalRect>,
    /// Ids owning each slot of `rects`.
    ids: Vec<FragmentId>,
    /// Cell-grid backups of the ids whose edges and payload rounding moved, by fragment id.
    cells: FxHashMap<FragmentId, CellBackup>,
}

#[derive(Clone, Copy, Debug)]
struct CellBackup {
    border: PhysicalEdges,
    padding: PhysicalEdges,
    payload: FragmentPayload,
}

impl RoundBackup {
    fn grow_slots(&mut self, len: usize) {
        if self.slots.len() < len {
            let target = len.max(self.slots.len() + self.slots.len() / 8 + 16);
            self.slots.reserve_exact(target - self.slots.len());
            self.slots.resize(target, 0);
        }
    }

    /// One more than the slot of `id` in `rects`, or zero when it has none.
    fn slot_of(&self, id: FragmentId) -> u32 {
        if self.slots.is_empty() {
            return match self.ids.iter().position(|&other| other == id) {
                Some(at) => at as u32 + 1,
                None => 0,
            };
        }
        self.slots.get(id.index() as usize).copied().unwrap_or(0)
    }

    /// Build the dense slot table once the differing rects outnumber a short search.
    fn build_slots(&mut self) {
        let last = self
            .ids
            .iter()
            .map(|id| id.index() as usize + 1)
            .max()
            .unwrap_or(0);
        self.slots = Vec::new();
        self.grow_slots(last);
        for (at, &id) in self.ids.iter().enumerate() {
            self.slots[id.index() as usize] = at as u32 + 1;
        }
    }

    /// Give back room when there is much of it. Each list moves for that, and grows by an eighth.
    fn trim(&mut self) {
        if self.rects.capacity() - self.rects.len() > self.rects.len() / 4 {
            self.rects.shrink_to_fit();
            self.ids.shrink_to_fit();
        }
        if self.ids.len() <= SPARSE_RECTS {
            self.slots = Vec::new();
        } else {
            let last = self
                .ids
                .iter()
                .map(|id| id.index() as usize + 1)
                .max()
                .unwrap_or(0);
            if self.slots.len() > last + last / 2 + 64 {
                self.slots.truncate(last);
                self.slots.shrink_to_fit();
            }
        }
        self.present.trim_to(self.present.last_set());
    }

    fn remove_slot(&mut self, at: usize) {
        let Some(last_id) = self.ids.pop() else {
            return;
        };
        let last_rect = self.rects.pop().expect("slot rect");
        if at < self.rects.len() {
            self.rects[at] = last_rect;
            self.ids[at] = last_id;
            if !self.slots.is_empty() {
                self.slots[last_id.index() as usize] = at as u32 + 1;
            }
        }
    }

    /// Restore the previous pass's unrounded fragment geometry.
    pub(crate) fn restore(&mut self, tree: &mut FragmentTree) {
        for (&id, &rect) in self.ids.iter().zip(&self.rects) {
            #[cfg(test)]
            crate::fragment_visits::visit();
            if let Some(fragment) = tree.get_mut(id) {
                fragment.border_rect = rect;
            }
        }
        for (&id, backup) in &self.cells {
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
        self.present.clear();
        for id in self.ids.drain(..) {
            if let Some(slot) = self.slots.get_mut(id.index() as usize) {
                *slot = 0;
            }
        }
        self.slots = Vec::new();
        self.rects.clear();
        self.cells.clear();
    }

    /// Release all backing buffers when the previous fragment tree is discarded.
    pub(crate) fn release(&mut self) {
        *self = Self::default();
    }

    /// Payload before rounding to a grid of cells. That can move the lines of a fragment, and then
    /// both the old and the new ones are in use.
    pub(crate) fn payload(&self, id: FragmentId) -> Option<FragmentPayload> {
        self.cells.get(&id).map(|cell| cell.payload)
    }

    /// Follow lines that moved or went away. The next pass restores this payload, and would point
    /// the fragment at the lines of another one.
    pub(crate) fn set_payload(&mut self, id: FragmentId, payload: FragmentPayload) {
        if let Some(cell) = self.cells.get_mut(&id) {
            cell.payload = payload;
        }
    }

    /// Drop the state of a freed fragment. Another one gets its id, and without a rect of its own
    /// the next pass would give it this one.
    pub(crate) fn forget(&mut self, id: FragmentId) {
        let index = id.index() as usize;
        self.present.clear_bit(id.index());
        let slot = self.slot_of(id);
        if slot != 0 {
            if let Some(entry) = self.slots.get_mut(index) {
                *entry = 0;
            }
            self.remove_slot((slot - 1) as usize);
        }
        self.cells.remove(&id);
    }

    /// Record the unrounded rect of `id`, comparing with what rounding left in the tree. A rect
    /// that is the same in both directions takes no space.
    pub(crate) fn save_rect(&mut self, tree: &FragmentTree, id: FragmentId, rect: PhysicalRect) {
        let Some(rounded) = tree.get(id).map(|fragment| fragment.border_rect) else {
            self.forget(id);
            return;
        };
        self.save_rounded(id, rect, rounded);
    }

    /// Record `rect` against the `rounded` rect a caller already holds, so the tree is read once.
    fn save_rounded(&mut self, id: FragmentId, rect: PhysicalRect, rounded: PhysicalRect) {
        let index = id.index();
        self.present.set(index);
        let slot = self.slot_of(id);
        if !same_bits(rounded, rect) {
            if slot != 0 {
                self.rects[(slot - 1) as usize] = rect;
            } else {
                if self.rects.len() == self.rects.capacity() {
                    let extra = (self.rects.len() / 8).max(16);
                    self.rects.reserve_exact(extra);
                    self.ids.reserve_exact(extra);
                }
                self.rects.push(rect);
                self.ids.push(id);
                if !self.slots.is_empty() {
                    if self.slots.len() <= index as usize {
                        self.grow_slots(index as usize + 1);
                    }
                    self.slots[index as usize] = self.rects.len() as u32;
                } else if self.ids.len() > SPARSE_RECTS {
                    self.build_slots();
                }
            }
        } else if slot != 0 {
            if let Some(entry) = self.slots.get_mut(index as usize) {
                *entry = 0;
            }
            self.remove_slot((slot - 1) as usize);
        }
    }

    /// Unrounded border rect recorded for `id`, when present. A fragment whose rect did not
    /// change keeps the one in the tree.
    pub(crate) fn unrounded_rect(
        &self,
        tree: &FragmentTree,
        id: FragmentId,
    ) -> Option<PhysicalRect> {
        #[cfg(test)]
        crate::lookup_steps::record();
        let index = id.index();
        if !self.present.contains(index) {
            return None;
        }
        let slot = self.slot_of(id);
        if slot != 0 {
            Some(self.rects[(slot - 1) as usize])
        } else {
            Some(tree.get(id)?.border_rect)
        }
    }

    /// Unrounded border and padding edges recorded for `id`.
    pub(crate) fn unrounded_edges(&self, id: FragmentId) -> Option<(PhysicalEdges, PhysicalEdges)> {
        let cell = self.cells.get(&id)?;
        Some((cell.border, cell.padding))
    }
}

pub(crate) fn snap(value: f32, step: f32) -> f32 {
    if !value.is_finite() {
        return value;
    }
    round_away(value / step) * step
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
    if style.border_collapse() != BorderCollapse::Collapse {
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

/// Where a rounded fragment sits, and the head of the children that come next.
struct Rounded {
    origins: (f32, f32, f32, f32),
    first_child: Option<FragmentId>,
}

/// The grid is a character cell grid only when it is coarser than the layout unit on an axis.
fn uses_cell_grid(grid: (f32, f32)) -> bool {
    grid.0 > 1.0 || grid.1 > 1.0
}

fn round_fragment(
    tree: &mut FragmentTree,
    boxes: &BoxTree,
    grid: (f32, f32),
    backup: &mut RoundBackup,
    id: FragmentId,
    rect_override: Option<PhysicalRect>,
    parent: (f32, f32, f32, f32),
) -> Option<Rounded> {
    #[cfg(test)]
    crate::fragment_visits::visit();
    let fragment = tree.get(id).copied()?;
    let rect = rect_override.unwrap_or(fragment.border_rect);
    let (parent_x, parent_y, rounded_parent_x, rounded_parent_y) = parent;
    let pos = (parent_x + rect.x, parent_y + rect.y);
    let far = (pos.0 + rect.width, pos.1 + rect.height);
    let use_cell_grid = uses_cell_grid(grid);
    // cell_steps gives the grid back for every fragment when no axis is a cell grid.
    let steps = if use_cell_grid {
        cell_steps(&fragment, boxes, grid)
    } else {
        grid
    };
    let rounded_pos = (snap(pos.0, steps.0), snap(pos.1, steps.1));
    let rounded_far = (snap(far.0, steps.0), snap(far.1, steps.1));
    let new_rect = PhysicalRect {
        x: rounded_pos.0 - rounded_parent_x,
        y: rounded_pos.1 - rounded_parent_y,
        width: (rounded_far.0 - rounded_pos.0).max(0.0),
        height: (rounded_far.1 - rounded_pos.1).max(0.0),
    };
    if use_cell_grid {
        let border = fragment.border(tree);
        let padding = fragment.padding(tree);
        let payload = fragment.payload();
        let cell = CellBackup {
            border,
            padding,
            payload,
        };
        backup.cells.insert(id, cell);
        apply_cell_grid(tree, id, pos, far, steps, border, padding);
    }
    if let Some(target) = tree.get_mut(id) {
        target.border_rect = new_rect;
        backup.save_rounded(id, rect, new_rect);
    } else {
        backup.forget(id);
    }
    Some(Rounded {
        origins: (pos.0, pos.1, rounded_pos.0, rounded_pos.1),
        first_child: fragment.first_child,
    })
}

fn push_children(
    tree: &FragmentTree,
    first_child: Option<FragmentId>,
    origins: (f32, f32, f32, f32),
    stack: &mut Vec<(FragmentId, (f32, f32, f32, f32))>,
) {
    let mut child = first_child;
    while let Some(child_id) = child {
        stack.push((child_id, origins));
        child = tree.get(child_id).and_then(|f| f.next_sibling);
    }
}

/// Snap `root` and everything in it, each child from its parent's cumulative origins.
fn round_walk(
    tree: &mut FragmentTree,
    boxes: &BoxTree,
    grid: (f32, f32),
    backup: &mut RoundBackup,
    root: FragmentId,
    rect_override: Option<PhysicalRect>,
    parent: (f32, f32, f32, f32),
) {
    let Some(rounded) = round_fragment(tree, boxes, grid, backup, root, rect_override, parent)
    else {
        return;
    };
    let mut stack = Vec::new();
    push_children(tree, rounded.first_child, rounded.origins, &mut stack);
    while let Some((id, parent)) = stack.pop() {
        let Some(rounded) = round_fragment(tree, boxes, grid, backup, id, None, parent) else {
            continue;
        };
        push_children(tree, rounded.first_child, rounded.origins, &mut stack);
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
    round_walk(
        tree,
        boxes,
        grid,
        backup,
        root,
        None,
        (0.0f32, 0.0f32, 0.0f32, 0.0f32),
    );
    backup.trim();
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
    round_fragment(tree, boxes, LAYOUT_UNIT, backup, id, Some(rect), parent)
        .map(|rounded| rounded.origins)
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
        let view: &FragmentTree = tree;
        let children = view.children(id).filter_map(|child| {
            let own = view.get(child)?.border_rect;
            let rect = backup.unrounded_rect(view, child).unwrap_or(own);
            Some((child, rect, origins))
        });
        stack.extend(children);
    }
}

#[cfg(test)]
mod tests {
    use super::IdBits;

    #[test]
    fn id_bits_trim_to_the_ids_that_were_set() {
        let mut bits = IdBits::default();
        bits.set(3);
        bits.set(1000);
        assert_eq!(bits.last_set(), 1001);
        bits.clear_bit(1000);
        assert_eq!(bits.last_set(), 4);
        bits.trim_to(4);
        assert!(!bits.contains(1000));
        assert!(bits.contains(3));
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
    round_walk(tree, boxes, grid, backup, root, Some(root_rect), parent);
}
