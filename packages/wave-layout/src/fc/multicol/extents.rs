// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! How far content in columns gets out of its box. Boxes are measured as one long strip first, so
//! this is only known once the strip is cut and its pieces are in their columns.

use super::slice::BlockAxis;
use crate::fc::{union_rect, ScrollEnd};
use crate::fragment::FragmentTree;
use crate::geometry::{Direction, PhysicalRect, PhysicalSize, WritingMode};
use crate::FragmentId;

/// Whether content that does not fit goes on to the left.
pub(crate) fn reversed_x(mode: WritingMode, dir: Direction) -> bool {
    if mode.is_vertical() {
        return mode.starts_right();
    }
    dir == Direction::Rtl
}

/// Whether content that does not fit goes on to the top.
pub(crate) fn reversed_y(mode: WritingMode, dir: Direction) -> bool {
    mode.is_vertical() && ((dir == Direction::Rtl) != (mode == WritingMode::SidewaysLr))
}

/// The ink of some content, and the ends that a page can scroll to.
#[derive(Clone, Copy)]
pub(crate) struct Extents {
    pub(crate) ink: PhysicalRect,
    pub(crate) max: (f32, f32),
    pub(crate) min: (f32, f32),
}

impl Extents {
    /// Those of a text, which does not tell where its lines get out.
    pub(super) fn of_text(ink: PhysicalRect, scroll: PhysicalSize) -> Self {
        Self {
            ink,
            max: (scroll.width, scroll.height),
            min: (0.0, 0.0),
        }
    }

    /// Those of `area` and of the children of `parent`, which are where they stay.
    pub(super) fn of_children(
        tree: &FragmentTree,
        parent: FragmentId,
        area: PhysicalRect,
        (reverse_x, reverse_y): (bool, bool),
    ) -> Self {
        let mut all = Self {
            ink: area,
            max: (area.x + area.width, area.y + area.height),
            min: (area.x, area.y),
        };
        for child in tree.children(parent).filter_map(|id| tree.get(id)) {
            let rect = child.border_rect;
            let ink = child.ink_overflow(tree);
            let ink = PhysicalRect {
                x: rect.x + ink.x,
                y: rect.y + ink.y,
                ..ink
            };
            all.ink = union_rect(all.ink, ink);
            let size = ScrollEnd::default().child_size(child, tree, 0.0, 0.0, (0.0, 0.0));
            if reverse_x {
                all.min.0 = all.min.0.min(rect.x + rect.width - size.width);
            } else {
                all.max.0 = all.max.0.max(rect.x + size.width);
            }
            if reverse_y {
                all.min.1 = all.min.1.min(rect.y + rect.height - size.height);
            } else {
                all.max.1 = all.max.1.max(rect.y + size.height);
            }
        }
        all
    }

    /// Those of the columns of `parent`, which take `area` together. The end padding of a box that
    /// scrolls comes after the last column.
    pub(crate) fn of_columns(
        tree: &FragmentTree,
        parent: FragmentId,
        area: PhysicalRect,
        end: ScrollEnd,
        (reverse_x, reverse_y): (bool, bool),
    ) -> Self {
        let mut all = Self::of_children(tree, parent, area, (reverse_x, reverse_y));
        let size = PhysicalSize {
            width: area.width,
            height: area.height,
        };
        let padded = end.extent(true, size, size, (0.0, 0.0), (0.0, 0.0));
        if reverse_x {
            all.min.0 = all.min.0.min(area.x + area.width - padded.width);
        } else {
            all.max.0 = all.max.0.max(area.x + padded.width);
        }
        if reverse_y {
            all.min.1 = all.min.1.min(area.y + area.height - padded.height);
        } else {
            all.max.1 = all.max.1.max(area.y + padded.height);
        }
        all
    }

    /// What is left between `from` and `to` of a strip of `extent`, for the piece `whole` there.
    pub(super) fn cut(
        mut self,
        (from, to): (f32, f32),
        extent: f32,
        whole: PhysicalRect,
        axis: BlockAxis,
    ) -> Self {
        let own = axis.extent(whole);
        let start = axis.child_offset(extent, self.ink);
        let end = start + axis.extent(self.ink);
        let start = if from > 0.0 { 0.0 } else { start.min(0.0) };
        let end = (end.min(to) - from).max(own);
        if axis.vertical {
            self.ink.x = if axis.reversed { own - end } else { start };
            self.ink.width = end - start;
            self.max.0 = (self.max.0.min(to) - from).max(own);
        } else {
            (self.ink.y, self.ink.height) = (start, end - start);
            self.max.1 = (self.max.1.min(to) - from).max(own);
        }
        self
    }

    /// The size to scroll over in a box of the size of `whole`.
    pub(crate) fn scroll_size(&self, whole: PhysicalRect) -> PhysicalSize {
        PhysicalSize {
            width: self.max.0.max(whole.width) - self.min.0.min(0.0),
            height: self.max.1.max(whole.height) - self.min.1.min(0.0),
        }
    }
}
