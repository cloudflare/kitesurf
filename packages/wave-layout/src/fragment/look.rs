// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What a text looks like to the boxes around it, and how a box gets another text with the same
//! look. Nothing else of the page changes then.

use wave_dom::NodeId;

use super::{FragmentMark, FragmentPayload, FragmentTree, FLAG_CUSTOM_INK, FLAG_CUSTOM_SCROLL};
use crate::geometry::{PhysicalRect, PhysicalSize};
use crate::{BoxId, FragmentId};

/// All that a container reads of a text that it laid out: the size, where the lines are, and how
/// far they reach out of the box. An overflow is only there if the box has one of its own.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Look {
    pub(crate) keeps_lines: bool,
    pub(crate) has_lines: bool,
    size: PhysicalSize,
    baselines: [Option<f32>; 2],
    is_baseline_in_children: bool,
    ink: Option<PhysicalRect>,
    scroll: Option<PhysicalSize>,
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
        Some(Look {
            keeps_lines,
            has_lines: lines > 0,
            size: fragment.border_size(),
            baselines: [fragment.first_baseline(), fragment.last_baseline()],
            is_baseline_in_children: fragment.baseline_in_children(),
            ink: has(FLAG_CUSTOM_INK).then(|| fragment.ink_overflow(self)),
            scroll: has(FLAG_CUSTOM_SCROLL).then(|| fragment.scroll_overflow(self)),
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
        Some(end.fold(0.0, f32::max) - layout.shift.1)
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
        let mut stack: Vec<FragmentId> = self.children(id).collect();
        while let Some(id) = stack.pop() {
            boxes.extend(self.get(id).map(|fragment| fragment.box_id));
            stack.extend(self.children(id));
        }
        boxes
    }

    /// Give `old` the text of `new`, which was laid out after `before` and looks the same. Unlike
    /// text that gets its lines back, it can be without lines again.
    pub(crate) fn swap_text(&mut self, old: FragmentId, new: FragmentId, before: &FragmentMark) {
        let shift = self.evicted_layout(old).map(|layout| layout.shift);
        let layout = self.evicted_layouts.remove(&new);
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
            let stand_in = self
                .get_mut(added)
                .filter(|added| added.parent == Some(new));
            if let Some(stand_in) = stand_in {
                stand_in.parent = Some(old);
            }
        }
        if let Some(mut layout) = layout {
            layout.shift = shift.unwrap_or_default();
            self.evicted_layouts.insert(old, layout);
        }
    }

    /// Forget where a text was that is not on the page any more, or not where the last layout found
    /// it. Only a pass would do that otherwise.
    pub(crate) fn forget_inline_node(&mut self, node: NodeId) {
        self.inline_node_fragment.remove(&node);
    }
}
