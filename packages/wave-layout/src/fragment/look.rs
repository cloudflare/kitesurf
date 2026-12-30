// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What a text looks like to the boxes around it, and how a box gets another text with the same
//! look. Nothing else of the page changes then.

use smallvec::SmallVec;
use wave_dom::NodeId;

use super::{
    FragmentMark, FragmentPayload, FragmentTree, SlotKind, FLAG_CUSTOM_INK, FLAG_CUSTOM_SCROLL,
};
use crate::geometry::{PhysicalRect, PhysicalSize};
use crate::{BoxId, FragmentId};

const LOOK_BASELINE_IN_CHILDREN: u8 = 1 << 0;
const LOOK_HAS_FIRST: u8 = 1 << 1;
const LOOK_HAS_LAST: u8 = 1 << 2;
const LOOK_HAS_INK: u8 = 1 << 3;
const LOOK_HAS_SCROLL: u8 = 1 << 4;

/// All that a container reads of a text that it laid out: the size, where the lines are, and how
/// far they reach out of the box. An overflow is only there if the box has one of its own.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Look {
    size: PhysicalSize,
    first_baseline: f32,
    last_baseline: f32,
    ink: PhysicalRect,
    scroll: PhysicalSize,
    pub(crate) keeps_lines: bool,
    pub(crate) has_lines: bool,
    flags: u8,
}

fn option_f32_eq(a: bool, x: f32, b: bool, y: f32) -> bool {
    match (a, b) {
        (true, true) => x == y,
        (false, false) => true,
        _ => false,
    }
}

impl PartialEq for Look {
    fn eq(&self, other: &Self) -> bool {
        let has = |flags: u8, bit: u8| flags & bit != 0;
        self.keeps_lines == other.keeps_lines
            && self.has_lines == other.has_lines
            && self.size == other.size
            && option_f32_eq(
                has(self.flags, LOOK_HAS_FIRST),
                self.first_baseline,
                has(other.flags, LOOK_HAS_FIRST),
                other.first_baseline,
            )
            && option_f32_eq(
                has(self.flags, LOOK_HAS_LAST),
                self.last_baseline,
                has(other.flags, LOOK_HAS_LAST),
                other.last_baseline,
            )
            && has(self.flags, LOOK_BASELINE_IN_CHILDREN)
                == has(other.flags, LOOK_BASELINE_IN_CHILDREN)
            && option_rect_eq(
                has(self.flags, LOOK_HAS_INK),
                self.ink,
                has(other.flags, LOOK_HAS_INK),
                other.ink,
            )
            && option_size_eq(
                has(self.flags, LOOK_HAS_SCROLL),
                self.scroll,
                has(other.flags, LOOK_HAS_SCROLL),
                other.scroll,
            )
    }
}

fn option_rect_eq(a: bool, x: PhysicalRect, b: bool, y: PhysicalRect) -> bool {
    match (a, b) {
        (true, true) => x == y,
        (false, false) => true,
        _ => false,
    }
}

fn option_size_eq(a: bool, x: PhysicalSize, b: bool, y: PhysicalSize) -> bool {
    match (a, b) {
        (true, true) => x == y,
        (false, false) => true,
        _ => false,
    }
}

impl Look {
    pub(crate) fn with_size(self, width: f32, height: f32) -> Self {
        let size = PhysicalSize { width, height };
        Self { size, ..self }
    }
}

impl FragmentTree {
    pub(crate) fn look_of(&self, id: FragmentId) -> Option<Look> {
        let fragment = self.get(id)?;
        let (keeps_lines, lines) = match fragment.payload() {
            FragmentPayload::LineRange { len, .. } => (true, len),
            FragmentPayload::EvictedInline { line_count } => (false, line_count),
            _ => return None,
        };
        let has = |flag: u32| fragment.flags & flag != 0;
        let (first, last) = (fragment.first_baseline(), fragment.last_baseline());
        let mut flags = 0u8;
        if fragment.baseline_in_children() {
            flags |= LOOK_BASELINE_IN_CHILDREN;
        }
        if first.is_some() {
            flags |= LOOK_HAS_FIRST;
        }
        if last.is_some() {
            flags |= LOOK_HAS_LAST;
        }
        let ink = has(FLAG_CUSTOM_INK);
        if ink {
            flags |= LOOK_HAS_INK;
        }
        let scroll = has(FLAG_CUSTOM_SCROLL);
        if scroll {
            flags |= LOOK_HAS_SCROLL;
        }
        Some(Look {
            keeps_lines,
            has_lines: lines > 0,
            size: fragment.border_size(),
            first_baseline: first.unwrap_or(0.0),
            last_baseline: last.unwrap_or(0.0),
            ink: if ink {
                fragment.ink_overflow(self)
            } else {
                PhysicalRect::default()
            },
            scroll: if scroll {
                fragment.scroll_overflow(self)
            } else {
                PhysicalSize::default()
            },
            flags,
        })
    }

    /// Where the last line of a text ends, before a table cell moved it. That tells the cell how
    /// far to move it.
    pub(crate) fn lines_end(&self, id: FragmentId) -> Option<f32> {
        let (fragment, layout) = (self.get(id)?, self.evicted_layout(id)?);
        if matches!(fragment.payload(), FragmentPayload::EvictedInline { .. }) {
            return Some(layout.lines_end);
        }
        let lines = self.lines_for(fragment).iter();
        let end = lines.map(|line| line.rect.y + line.rect.height);
        let shift = self.evicted_shift(id).map_or(0.0, |shift| shift.1);
        Some(end.fold(0.0, f32::max) - shift)
    }

    /// Where the first line of a text starts. The marker of a list item around the text goes there
    /// if something pushes the line in.
    pub(crate) fn first_line_start(&self, id: FragmentId) -> Option<f32> {
        let line = self.lines_for(self.get(id)?).first()?;
        Some(line.rect.x)
    }

    /// The boxes of all fragments in `id`, without its own. A box can have more than one there, and
    /// comes up once for each.
    pub(crate) fn boxes_in(&self, id: FragmentId) -> Vec<BoxId> {
        let mut boxes = Vec::new();
        let mut stack: SmallVec<[FragmentId; 8]> = self.children(id).collect();
        while let Some(id) = stack.pop() {
            boxes.extend(self.get(id).map(|fragment| fragment.box_id));
            stack.extend(self.children(id));
        }
        boxes
    }

    /// Give `old` the text of `new`, which was laid out after `before` and looks the same. Unlike
    /// text that gets its lines back, it can be without lines again.
    pub(crate) fn swap_text(&mut self, old: FragmentId, new: FragmentId, before: &FragmentMark) {
        let shift = self.evicted_shift(old);
        let layout = self.evicted_layouts.remove(new);
        self.evicted_shifts.remove(&new);
        let partial = self.partial_lines.remove(&new);
        let lines = self.evicted_lines.remove(&new);
        let overflow = self.get(old).map(|fragment| {
            let ink = fragment.ink_overflow(self);
            (ink, fragment.scroll_overflow(self))
        });
        self.shift_content(new, shift.unwrap_or_default());
        self.drop_inline_boxes(before, |tree, id| tree.stand_in_owner(id) == Some(old));
        self.replace_fragment_content(old, new);
        if let Some((ink, scroll)) = overflow {
            self.set_ink_overflow(old, ink);
            self.set_scroll_overflow(old, scroll);
        }
        for index in before.alloc_order..self.alloc_order.len() {
            let added = self.alloc_order[index];
            let is_moved = self
                .get(added)
                .is_some_and(|fragment| fragment.parent == Some(new));
            if is_moved {
                if let Some(stand_in) = self.get_mut(added) {
                    stand_in.parent = Some(old);
                }
                self.marks_above(added);
            }
        }
        if let Some(layout) = layout {
            self.evicted_layouts.insert(old, layout);
            self.set_evicted_shift(old, shift.unwrap_or_default());
            match partial {
                Some(partial) => {
                    self.partial_lines.insert(old, partial);
                }
                None => {
                    self.partial_lines.remove(&old);
                }
            }
            if let Some(lines) = lines {
                self.evicted_lines.insert(old, lines);
            } else {
                self.evicted_lines.remove(&old);
            }
        }
    }

    /// Forget where a text was that is not on the page any more, or not where the last layout found
    /// it. Only a pass would do that otherwise.
    pub(crate) fn forget_inline_node(&mut self, node: NodeId) {
        self.node_fragments.remove(SlotKind::Inline, &node);
    }
}
